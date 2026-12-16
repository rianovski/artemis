import { Fragment, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsEvents, ObsKubernetes, ObsRightsize, ObsHosts, ObsImageUsage, ObsPlacement, ObsPod, ObsAdvisory, ObsSecurityWorkload, ObsVulnerabilityUsage, ObsWorkloads, ObsWorkspace } from "../api/observability.ts";
import { compensatingControls, cweName, decodeCvss, pct, urgencyOf } from "../domain/observabilityCvss.ts";
import { entityKey, workloadOfPod, type PanelEntity } from "../domain/observabilityEntity.ts";
import { SidePanel } from "./observabilityKit.tsx";
import { Stat, bytes, millicores, usePageData } from "./observabilityShared.tsx";
import { ConnectedTo, EntityLink } from "./observabilityEntity.tsx";
import { PodPanel } from "./ObservabilityService.tsx";
import { EventList } from "./ObservabilityPodPanel.tsx";
import { workloadFindings, type WorkloadFinding } from "../domain/observabilityWorkload.ts";
import { HostPanel } from "./ObservabilityInfra.tsx";
import { ServicePreviewPanel } from "./ObservabilityServicePreview.tsx";

// Phase 13.0: the panels a link opens. They stack in the order opened; only
// the top one closes on Escape, and the address keeps the stack (panel=…).

type Props = { api: ObservabilityApi; workspace: ObsWorkspace; range: string; teams?: ReadonlyMap<string, string> };

export function EntityPanels({ api, workspace, range, teams, panels, onClose }: Props & { panels: PanelEntity[]; onClose: (index: number) => void }) {
  return <>{panels.map((p, i) => <Fragment key={`${i}:${entityKey(p)}`}>
    <EntityPanel api={api} workspace={workspace} range={range} teams={teams} entity={p} onClose={() => onClose(i)} />
  </Fragment>)}</>;
}

function EntityPanel({ entity, onClose, ...props }: Props & { entity: PanelEntity; onClose: () => void }) {
  switch (entity.kind) {
    case "service-preview": return <ServicePreviewPanel {...props} service={entity.name} onClose={onClose} />;
    case "pod": return <PodPanel {...props} namespace={entity.namespace} pod={entity.name} onClose={onClose} />;
    case "node": return <NodePanel {...props} node={entity.name} onClose={onClose} />;
    case "workload": return <WorkloadPanel {...props} namespace={entity.namespace} name={entity.name} onClose={onClose} />;
    case "namespace": return <NamespacePanel {...props} namespace={entity.name} onClose={onClose} />;
    case "image": return <ImagePanel {...props} image={entity.name} onClose={onClose} />;
    case "cve": return <CvePanel {...props} id={entity.id} onClose={onClose} />;
  }
}

const usePods = ({ api, workspace, range }: Props) =>
  usePageData<ObsWorkloads>(() => api.workloads(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range]);

const ownerOf = (p: ObsPod) => workloadOfPod(p.pod, p.owner, p.owner_kind);

const useKube = ({ api, workspace, range }: Props) =>
  usePageData<ObsKubernetes>(() => api.kubernetes(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range]);
const useEvents = ({ api, workspace, range }: Props) =>
  usePageData<ObsEvents>(() => api.events(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range]);

function WorkloadFindings({ findings, healthy }: { findings: WorkloadFinding[]; healthy: string }) {
  if (!findings.length) return <div className="obs-callout is-ok"><strong>Nothing needs attention.</strong> {healthy}</div>;
  return <ul className="obs-finding-list">{findings.map((f, i) => <li key={i} className={`is-${f.severity}`}>
    <div className="obs-finding-head"><span className={`obs-chip is-${f.severity}`}>{f.severity === "bad" ? "problem" : f.severity === "warn" ? "warning" : "advice"}</span><strong>{f.title}</strong></div>
    <p>{f.evidence}</p>
    <ol className="obs-steps">{f.steps.map((s) => <li key={s}>{s}</li>)}</ol>
  </li>)}</ul>;
}

const ADVICE: Record<string, [string, string]> = { under: ["warn", "below use"], over: ["info", "far above use"], missing: ["info", "not set"] };
const advice = (a: string) => (ADVICE[a] ? <span className={`obs-chip is-${ADVICE[a][0]}`}>{ADVICE[a][1]}</span> : <span className="obs-chip is-ok">fits</span>);

/** Requests and limits against the peak each container reached in the range. */
function Rightsizing({ rows }: { rows: ObsRightsize[] }) {
  if (!rows.length) return <p className="muted obs-empty">No request or usage reported for these containers in this range.</p>;
  return <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table">
    <thead><tr><th>Pod / container</th><th className="num">CPU request</th><th className="num">CPU peak</th><th>CPU</th><th className="num">Memory request</th><th className="num">Limit</th><th className="num">Peak</th><th>Memory</th></tr></thead>
    <tbody>{rows.map((r) => <tr key={`${r.pod}/${r.container}`}>
      <td><EntityLink entity={{ kind: "pod", namespace: r.namespace, name: r.pod }} code /><small className="muted obs-block">{r.container}</small></td>
      <td className="num">{millicores(r.cpu_request)}</td><td className="num">{millicores(r.cpu_peak)}</td><td>{advice(r.cpu_advice)}</td>
      <td className="num">{bytes(r.memory_request_bytes)}</td><td className="num">{bytes(r.memory_limit_bytes)}</td><td className="num">{bytes(r.memory_peak_bytes)}</td><td>{advice(r.memory_advice)}</td>
    </tr>)}</tbody>
  </table></div>;
}

function NodePanel({ node, onClose, ...props }: Props & { node: string; onClose: () => void }) {
  const hosts = usePageData<ObsHosts>(() => props.api.hosts(props.workspace.cluster, props.workspace.project, props.range), [props.api, props.workspace.cluster, props.workspace.project, props.range]);
  return <HostPanel {...props} tick={0} host={node} hosts={hosts.data} onClose={onClose} />;
}

/** Pods as a table whose every name opens. */
function PodTable({ pods, showWorkload = true }: { pods: ObsPod[]; showWorkload?: boolean }) {
  if (!pods.length) return <p className="muted obs-empty">No pods in this range.</p>;
  return <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table">
    <thead><tr><th>Pod</th>{showWorkload && <th>Workload</th>}<th>Node</th><th>Phase</th><th className="num">Restarts</th><th className="num">CPU</th><th className="num">Memory</th></tr></thead>
    <tbody>{pods.map((p) => <tr key={`${p.namespace}/${p.pod}`}>
      <td><EntityLink entity={{ kind: "pod", namespace: p.namespace, name: p.pod }} code /></td>
      {showWorkload && <td><EntityLink entity={{ kind: "workload", namespace: p.namespace, name: ownerOf(p) }} /></td>}
      <td>{p.node ? <EntityLink entity={{ kind: "node", name: p.node }} /> : "-"}</td>
      <td>{p.phase || "-"}</td><td className="num">{p.restarts}</td><td className="num">{millicores(p.cpu_cores)}</td><td className="num">{bytes(p.memory_bytes)}</td>
    </tr>)}</tbody>
  </table></div>;
}

const sevClass = (s: string) => (s === "critical" ? "bad" : s === "high" ? "warn" : "info");

function WorkloadPanel({ namespace, name, onClose, ...props }: Props & { namespace: string; name: string; onClose: () => void }) {
  const pods = usePods(props);
  const mine = pods.data?.pods.filter((p) => p.namespace === namespace && ownerOf(p) === name) ?? [];
  // The runs of a CronJob read as the CronJob they belong to.
  const ownKind = mine.find((p) => p.owner_kind)?.owner_kind ?? "";
  const kind = ownKind === "Job" && mine.some((p) => p.owner && p.owner !== name) ? "CronJob" : ownKind;
  const security = usePageData<ObsSecurityWorkload>(() => props.api.securityWorkload(props.workspace.cluster, props.workspace.project, props.range, namespace, name, kind),
    [props.api, props.workspace.cluster, props.workspace.project, props.range, namespace, name, kind]);
  const kube = useKube(props);
  const events = useEvents(props);
  const nodes = [...new Set(mine.map((p) => p.node).filter((n): n is string => !!n))];
  const restarts = mine.reduce((n, p) => n + p.restarts, 0);
  const podNames = new Set(mine.map((p) => p.pod));
  const controller = kube.data?.controllers.find((c) => c.namespace === namespace && c.name === name) ?? null;
  const issues = kube.data?.issues.filter((i) => i.namespace === namespace && podNames.has(i.pod)) ?? [];
  const sizing = kube.data?.rightsizing.filter((r) => r.namespace === namespace && podNames.has(r.pod)) ?? [];
  const myEvents = events.data?.events.filter((e) => e.namespace === namespace && ((e.pod && podNames.has(e.pod)) || e.title.includes(name))) ?? [];
  const findings = pods.data && kube.data ? workloadFindings({ kind: controller?.kind || kind, pods: mine, replicas: controller ? { desired: controller.desired, ready: controller.ready } : null, issues, sizing,
    vulnerabilities: security.data?.counts ?? null, failedControls: security.data?.controls.length ?? 0 }) : null;
  return <SidePanel label={`Workload ${name}`} onClose={onClose} header={<div><small className="muted">{kind || "Workload"} · {namespace}</small><h3 className="obs-panel-title">{name}</h3></div>}>
    <div className="obs-page">
      <ConnectedTo items={[{ label: "Namespace", entity: { kind: "namespace", name: namespace } }, ...nodes.map((n) => ({ label: "Node", entity: { kind: "node" as const, name: n } }))]} />
      {!pods.data ? <Skeleton lines={4} /> : <>
        <div className="card-grid obs-stats">
          <Stat label="Replicas" value={controller ? `${controller.ready}/${controller.desired}` : String(mine.length)} note={controller ? "ready / desired" : `${mine.filter((p) => p.phase === "Running").length} running`} state={controller && controller.ready < controller.desired ? (controller.ready === 0 ? "bad" : "warn") : undefined} />
          <Stat label="Restarts" value={String(restarts)} state={restarts > 0 ? "warn" : undefined} />
          <Stat label="Nodes" value={String(nodes.length)} note={nodes.length === 1 && mine.length > 1 ? "every pod on one node" : nodes.length === 1 ? "node" : "nodes hold its pods"} state={nodes.length === 1 && mine.length > 1 && kind !== "DaemonSet" ? "warn" : undefined} />
          <Stat label="CPU" value={millicores(mine.reduce((n, p) => n + (p.cpu_cores ?? 0), 0))} note={`${bytes(mine.reduce((n, p) => n + (p.memory_bytes ?? 0), 0))} memory`} />
        </div>
        <section className="obs-section"><h4>What needs attention</h4>{!findings ? <Skeleton lines={3} /> : <WorkloadFindings findings={findings} healthy="Every replica is ready, spread over nodes, and its containers are sized near what they use." />}</section>
        <section className="obs-section"><h4>Pods ({mine.length})</h4><PodTable pods={mine} showWorkload={false} /></section>
        <section className="obs-section"><h4>Requests against use</h4>{!kube.data ? <Skeleton lines={3} /> : <Rightsizing rows={sizing} />}</section>
        <section className="obs-section"><h4>Kubernetes events</h4>{!events.data ? <Skeleton lines={3} /> : <EventList events={myEvents} empty="No Kubernetes events for this workload in this range. The cluster keeps events for about an hour." />}</section>
      </>}
      <section className="obs-section"><h4>Security</h4>
        {security.error ? <p className="muted obs-empty">No security scan for this workload.</p> : !security.data ? <Skeleton lines={3} /> : <>
          <p className="muted">{security.data.counts.critical} critical · {security.data.counts.high} high · {security.data.counts.medium} medium · {security.data.counts.low} low vulnerabilities; {security.data.controls.length} failed configuration checks.</p>
          <VulnList rows={security.data.vulnerabilities.map((v) => ({ id: v.id, package: v.package, version: v.version, fixed: v.fixed, severity: v.severity, where: v.container }))} whereLabel="Container" />
        </>}
      </section>
    </div>
  </SidePanel>;
}

function NamespacePanel({ namespace, onClose, ...props }: Props & { namespace: string; onClose: () => void }) {
  const pods = usePods(props);
  const mine = pods.data?.pods.filter((p) => p.namespace === namespace) ?? [];
  const workloads = [...new Set(mine.map(ownerOf))].sort();
  const kube = useKube(props);
  const events = useEvents(props);
  const controllers = kube.data?.controllers.filter((c) => c.namespace === namespace) ?? [];
  const sizing = kube.data?.rightsizing.filter((r) => r.namespace === namespace) ?? [];
  const pvcs = kube.data?.pvcs.filter((p) => p.namespace === namespace) ?? [];
  const nsEvents = events.data?.events.filter((e) => e.namespace === namespace) ?? [];
  // One finding list per workload, so the namespace says which workload is the problem.
  const perWorkload = pods.data && kube.data ? workloads.map((w) => {
    const ps = mine.filter((p) => ownerOf(p) === w), names = new Set(ps.map((p) => p.pod));
    const c = controllers.find((x) => x.name === w);
    return { w, f: workloadFindings({ kind: c?.kind || ps.find((p) => p.owner_kind)?.owner_kind || "", pods: ps, replicas: c ? { desired: c.desired, ready: c.ready } : null,
      issues: kube.data!.issues.filter((i) => i.namespace === namespace && names.has(i.pod)), sizing: sizing.filter((r) => names.has(r.pod)) }) };
  }).filter((x) => x.f.some((f) => f.severity !== "info")) : null;
  const reqCpu = sizing.reduce((n, r) => n + (r.cpu_request ?? 0), 0), reqMem = sizing.reduce((n, r) => n + (r.memory_request_bytes ?? 0), 0);
  return <SidePanel label={`Namespace ${namespace}`} onClose={onClose} header={<div><small className="muted">Namespace</small><h3 className="obs-panel-title">{namespace}</h3></div>}>
    <div className="obs-page">
      {!pods.data ? <Skeleton lines={4} /> : <>
        <div className="card-grid obs-stats">
          <Stat label="Pods" value={String(mine.length)} note={`${mine.filter((p) => p.phase === "Running").length} running, ${workloads.length} workload${workloads.length === 1 ? "" : "s"}`} />
          <Stat label="Restarts" value={String(mine.reduce((n, p) => n + p.restarts, 0))} />
          <Stat label="CPU requested" value={millicores(reqCpu)} note={`using ${millicores(mine.reduce((n, p) => n + (p.cpu_cores ?? 0), 0))}`} />
          <Stat label="Memory requested" value={bytes(reqMem)} note={`using ${bytes(mine.reduce((n, p) => n + (p.memory_bytes ?? 0), 0))}`} />
        </div>
        <section className="obs-section"><h4>What needs attention</h4>{!perWorkload ? <Skeleton lines={3} /> : !perWorkload.length
          ? <div className="obs-callout is-ok"><strong>Nothing needs attention.</strong> Every workload here has its replicas ready and no container is failing or near its memory limit.</div>
          : perWorkload.map(({ w, f }) => <div key={w} className="obs-section"><h5><EntityLink entity={{ kind: "workload", namespace, name: w }} /></h5><WorkloadFindings findings={f.filter((x) => x.severity !== "info")} healthy="" /></div>)}</section>
        <section className="obs-section"><h4>Workloads ({workloads.length})</h4>
          {!workloads.length ? <p className="muted obs-empty">No workload of this workspace runs here.</p> : <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table">
            <thead><tr><th>Workload</th><th>Kind</th><th className="num">Ready</th><th className="num">Pods</th><th className="num">Restarts</th></tr></thead>
            <tbody>{workloads.map((w) => { const c = controllers.find((x) => x.name === w); const ps = mine.filter((p) => ownerOf(p) === w);
              return <tr key={w}><td><EntityLink entity={{ kind: "workload", namespace, name: w }} /></td><td>{c?.kind || ps.find((p) => p.owner_kind)?.owner_kind || "-"}</td>
                <td className="num">{c ? <span className={c.ready < c.desired ? `obs-chip is-${c.ready === 0 ? "bad" : "warn"}` : undefined}>{c.ready}/{c.desired}</span> : "-"}</td><td className="num">{ps.length}</td><td className="num">{ps.reduce((n, p) => n + p.restarts, 0)}</td></tr>; })}</tbody>
          </table></div>}
        </section>
        {pvcs.length > 0 && <section className="obs-section"><h4>Volumes ({pvcs.length})</h4><div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table">
          <thead><tr><th>Claim</th><th>Class</th><th>Phase</th><th className="num">Requested</th></tr></thead>
          <tbody>{pvcs.map((v) => <tr key={v.name}><td><code>{v.name}</code></td><td>{v.storage_class || "-"}</td><td>{v.phase}</td><td className="num">{bytes(v.requested_bytes)}</td></tr>)}</tbody>
        </table></div></section>}
        <section className="obs-section"><h4>Pods ({mine.length})</h4><PodTable pods={mine} /></section>
        <section className="obs-section"><h4>Kubernetes events</h4>{!events.data ? <Skeleton lines={3} /> : <EventList events={nsEvents} empty="No Kubernetes events in this namespace in this range. The cluster keeps events for about an hour." />}</section>
      </>}
    </div>
  </SidePanel>;
}

const shortImage = (id: string) => (id.startsWith("sha256:") ? `${id.slice(0, 19)}…` : id);

function Placements({ rows }: { rows: ObsPlacement[] }) {
  return <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table">
    <thead><tr><th>Workload</th><th>Namespace</th><th>Container</th><th>Image</th></tr></thead>
    <tbody>{rows.map((p) => <tr key={`${p.namespace}/${p.workload}/${p.container}/${p.image_id}`}>
      <td><EntityLink entity={{ kind: "workload", namespace: p.namespace, name: p.workload }} />{p.workload_kind && <small className="muted obs-block">{p.workload_kind}</small>}</td>
      <td><EntityLink entity={{ kind: "namespace", name: p.namespace }} /></td>
      <td><code>{p.container}</code></td>
      <td><EntityLink entity={{ kind: "image", name: p.image_id }} code>{shortImage(p.image_id)}</EntityLink></td>
    </tr>)}</tbody>
  </table></div>;
}

type VulnRow = { id: string; package: string; version: string; fixed: string; severity: string; where?: string };

function VulnList({ rows, whereLabel }: { rows: VulnRow[]; whereLabel?: string }) {
  if (!rows.length) return <p className="muted obs-empty">No known vulnerabilities.</p>;
  return <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table">
    <thead><tr><th>Severity</th><th>Vulnerability</th><th>Package</th><th>Installed</th><th>Fixed in</th>{whereLabel && <th>{whereLabel}</th>}</tr></thead>
    <tbody>{rows.map((v) => <tr key={`${v.id}/${v.package}/${v.where ?? ""}`}>
      <td><span className={`obs-chip is-${sevClass(v.severity)}`}>{v.severity}</span></td>
      <td><EntityLink entity={{ kind: "cve", id: v.id }} code /></td>
      <td><code>{v.package}</code></td><td>{v.version || "-"}</td><td>{v.fixed || <span className="muted">no fix yet</span>}</td>
      {whereLabel && <td><code>{v.where}</code></td>}
    </tr>)}</tbody>
  </table></div>;
}

function ImagePanel({ image, onClose, ...props }: Props & { image: string; onClose: () => void }) {
  const { data, error } = usePageData<ObsImageUsage>(() => props.api.image(props.workspace.cluster, props.workspace.project, props.range, image), [props.api, props.workspace.cluster, props.workspace.project, props.range, image]);
  return <SidePanel label={`Image ${image}`} onClose={onClose} header={<div><small className="muted">Image (by digest)</small><h3 className="obs-panel-title"><code>{shortImage(image)}</code></h3></div>}>
    {error ? <p className="muted obs-empty">{error === "not found in this workspace" ? "No container of this workspace runs this image in this range." : error}</p> : !data ? <Skeleton lines={6} /> : <div className="obs-page">
      <p className="muted obs-break">Digest <code>{data.image_id}</code></p>
      <div className="card-grid obs-stats">
        <Stat label="Critical" value={String(data.counts.critical)} state={data.counts.critical ? "bad" : undefined} />
        <Stat label="High" value={String(data.counts.high)} state={data.counts.high ? "warn" : undefined} />
        <Stat label="Medium" value={String(data.counts.medium)} /><Stat label="Low" value={String(data.counts.low)} />
      </div>
      <section className="obs-section"><h4>Runs in ({data.placements.length})</h4><Placements rows={data.placements} /></section>
      <section className="obs-section"><h4>Vulnerabilities ({data.vulnerabilities.length})</h4><VulnList rows={data.vulnerabilities} /></section>
    </div>}
  </SidePanel>;
}

/** Public advisories for an id; only the id leaves the page. */
function advisories(id: string): Array<[string, string]> {
  const out: Array<[string, string]> = [["OSV", `https://osv.dev/vulnerability/${encodeURIComponent(id)}`]];
  if (/^CVE-\d{4}-\d+$/i.test(id)) out.push(["NVD", `https://nvd.nist.gov/vuln/detail/${encodeURIComponent(id.toUpperCase())}`]);
  if (/^GHSA-/i.test(id)) out.push(["GitHub advisory", `https://github.com/advisories/${encodeURIComponent(id)}`]);
  return out;
}

function CvePanel({ id, onClose, ...props }: Props & { id: string; onClose: () => void }) {
  const { data, error } = usePageData<ObsVulnerabilityUsage>(() => props.api.vulnerability(props.workspace.cluster, props.workspace.project, props.range, id), [props.api, props.workspace.cluster, props.workspace.project, props.range, id]);
  const advisory = usePageData<ObsAdvisory>(() => props.api.advisory(props.workspace.cluster, props.workspace.project, id), [props.api, props.workspace.cluster, props.workspace.project, id]);
  const adv = advisory.data;
  const cvss = adv?.cvss_vector ? decodeCvss(adv.cvss_vector) : null;
  const fixes = data ? [...new Map(data.packages.map((p) => [`${p.package}@${p.version}`, p])).values()] : [];
  // A fix the scanner did not know may be in the advisory.
  const advisoryFix = (pkg: string) => (adv?.affected ?? []).filter((a) => a.name === pkg || a.name.endsWith(`/${pkg}`) || pkg.endsWith(`/${a.name}`)).flatMap((a) => a.fixed ?? []);
  const severity = data?.severity || cvss?.severity || "";
  const urgency = urgencyOf({ kev: !!adv?.kev, epss: adv?.epss?.probability, score: cvss?.score, severity, vector: cvss?.values });
  const noFix = data ? fixes.some((p) => !p.fixed && !advisoryFix(p.package).length) : false;
  const details = adv?.details && adv.details !== adv.summary ? adv.details : "";
  return <SidePanel label={`Vulnerability ${id}`} onClose={onClose} header={<div><small className="muted">Vulnerability{severity ? ` · ${severity}` : ""}{cvss?.score != null ? ` · CVSS ${cvss.score.toFixed(1)}` : ""}</small><h3 className="obs-panel-title">{id}</h3>{adv?.summary && <p className="obs-cve-summary">{adv.summary}</p>}</div>}
    actions={<span className="obs-advisories">{advisories(id).map(([label, href]) => <a key={label} className="btn btn-secondary" href={href} target="_blank" rel="noreferrer noopener">{label} ↗</a>)}</span>}>
    {error ? <p className="muted obs-empty">{error === "not found in this workspace" ? "No image running in this workspace carries this vulnerability in this range." : error}</p> : !data ? <Skeleton lines={6} /> : <div className="obs-page">
      <div className={`obs-callout is-${urgency.level === "now" ? "bad" : urgency.level === "soon" ? "warn" : "ok"}`}>
        <strong>{urgency.label}</strong>{urgency.why.length > 0 && <>: {urgency.why.join("; ")}.</>}
        {!adv && !advisory.error && <span className="muted"> Reading the public advisory…</span>}
      </div>
      <div className="card-grid obs-stats">
        <Stat label="CVSS base score" value={cvss?.score != null ? cvss.score.toFixed(1) : cvss ? `v${cvss.version}` : "-"} note={cvss?.severity || (cvss ? "decoded, not scored" : "no vector published")} state={cvss?.score != null && cvss.score >= 9 ? "bad" : cvss?.score != null && cvss.score >= 7 ? "warn" : undefined} />
        <Stat label="Exploitation in 30 days" value={adv?.epss ? pct(adv.epss.probability) : "-"} note={adv?.epss ? `higher than ${Math.round(adv.epss.percentile * 100)}% of all CVEs (EPSS)` : adv?.sources?.epss === "unavailable" ? "EPSS could not be read" : "no EPSS score"} state={adv?.epss && adv.epss.probability >= 0.1 ? "bad" : undefined} />
        <Stat label="Exploited in the wild" value={adv ? (adv.kev ? "Yes" : "Not known") : "-"} note={adv?.kev ? `CISA KEV since ${adv.kev.date_added}` : adv?.sources?.kev === "unavailable" ? "CISA KEV could not be read" : "not in CISA KEV"} state={adv?.kev ? "bad" : undefined} />
        <Stat label="Images here" value={String(new Set(data.packages.map((p) => p.image_id)).size)} note={`${data.affected.length} workload${data.affected.length === 1 ? "" : "s"} affected`} />
      </div>
      {adv?.kev && <section className="obs-section"><h4>Known exploited</h4><div className="obs-callout is-bad">
        <p><strong>{adv.kev.name || id}</strong> is in CISA's Known Exploited Vulnerabilities catalogue since {adv.kev.date_added}{adv.kev.due_date ? `; US federal agencies had to fix it by ${adv.kev.due_date}` : ""}.{adv.kev.known_ransomware_use === "Known" ? " It is known to be used in ransomware campaigns." : ""}</p>
        {adv.kev.required_action && <p className="muted">Required action: {adv.kev.required_action}</p>}
      </div></section>}
      <section className="obs-section"><h4>What to change</h4>
        <ul className="obs-finding-list">{fixes.map((p) => {
          const fixed = p.fixed || advisoryFix(p.package).join(", ");
          return <li key={`${p.package}@${p.version}`} className={`is-${sevClass(p.severity)}`}>
            <div className="obs-finding-head"><span className={`obs-chip is-${sevClass(p.severity)}`}>{p.severity}</span><code>{p.package}</code><span>{p.version}</span></div>
            <p className="muted">{fixed ? <>Upgrade <code>{p.package}</code> from {p.version} to <strong>{fixed}</strong> or later{!p.fixed ? " (from the advisory; the scanner had no fixed version)" : ""}, then rebuild and redeploy the images below.</> : <>No fixed version is published yet. Apply the controls below until one ships.</>}</p>
          </li>;
        })}</ul>
        {noFix && <><h5 className="obs-subhead">Until a fix exists</h5><ul className="obs-steps">{compensatingControls(cvss?.values ?? {}).map((c) => <li key={c}>{c}</li>)}</ul></>}
      </section>
      {cvss && <section className="obs-section"><h4>How it can be exploited <small className="muted">CVSS {cvss.version}</small></h4>
        <dl className="obs-cvss">{cvss.metrics.map((m) => <div key={m.key} className={`is-${m.risk}`}><dt>{m.name}</dt><dd><strong>{m.value}</strong> <span className="muted">{m.meaning}</span></dd></div>)}</dl>
        <p className="muted obs-break"><code>{adv?.cvss_vector}</code></p>
      </section>}
      {(adv?.cwes?.length || details) ? <section className="obs-section"><h4>What the flaw is</h4>
        {adv?.cwes?.length ? <p className="obs-advisories">{adv.cwes.map((c) => <a key={c} className="obs-chip" href={`https://cwe.mitre.org/data/definitions/${encodeURIComponent(c.replace(/^CWE-/i, ""))}.html`} target="_blank" rel="noreferrer noopener">{c}{cweName(c) ? ` · ${cweName(c)}` : ""}</a>)}</p> : null}
        {details && <LongText text={details} />}
      </section> : null}
      <section className="obs-section"><h4>Affected in this workspace ({data.affected.length})</h4><Placements rows={data.affected} /></section>
      {adv?.references?.length ? <section className="obs-section"><h4>References ({adv.references.length})</h4>
        <ul className="obs-refs">{adv.references.slice(0, 20).map((r) => <li key={r.url}><span className="obs-chip">{r.type.toLowerCase()}</span> <a href={r.url} target="_blank" rel="noreferrer noopener">{hostOf(r.url)}</a> <span className="muted obs-break">{pathOf(r.url)}</span></li>)}</ul>
      </section> : null}
      <p className="muted obs-cve-sources">{advisory.error ? "The public advisory could not be read; workspace data is shown." : adv ? <>Description, CVSS, weakness and fixed versions from OSV{adv.sources?.osv === "cached" ? " (kept copy, OSV unreachable)" : adv.sources?.osv === "none" ? " (not listed)" : ""}; exploit probability from FIRST EPSS{adv.epss?.date ? ` of ${adv.epss.date}` : ""}; exploitation from CISA KEV. Read {new Date(adv.fetched_at).toLocaleString("en-GB")}.{adv.aliases?.length ? ` Also known as ${adv.aliases.join(", ")}.` : ""}</> : null}</p>
    </div>}
  </SidePanel>;
}

function LongText({ text }: { text: string }) {
  const [open, setOpen] = useState(false);
  const long = text.length > 600;
  return <div className="obs-cve-details"><p>{long && !open ? `${text.slice(0, 600).trimEnd()}…` : text}</p>
    {long && <button type="button" className="obs-link" onClick={() => setOpen(!open)}>{open ? "Show less" : "Show the full description"}</button>}</div>;
}

const hostOf = (u: string) => { try { return new URL(u).host; } catch { return u; } };
const pathOf = (u: string) => { try { const x = new URL(u); return x.pathname.length > 1 ? x.pathname : ""; } catch { return ""; } };
