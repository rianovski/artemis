// Manage Observability › APM tab (phase 17.0a/17.0b; not the APM pages in ObservabilityApm.tsx): an administrator turns APM on
// per namespace. The cluster's controller then gives each new pod of those
// namespaces OpenTelemetry's zero-code instrumentation for its workload's
// language, points a Datadog tracer it already has at the agent, and leaves a
// pod with its own OpenTelemetry SDK alone. Languages are detected by the
// agents; an administrator can name another one or turn a workload off.
import { useCallback, useEffect, useMemo, useState } from "react";
import { Dialog } from "../components/Dialog.tsx";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import { AGENT_CHART } from "./AgentInstallView.tsx";
import type { ObsAgentApm, ObsAgentCluster, ObsContainerIssue, ObservabilityApi } from "../api/observability.ts";
import { LANGUAGE_LABELS, actionText, apmChartOff, apmEnableCommand, apmApplyState, apmNamespaces, apmRows, cleanOverrides, crashingRows, restartCandidates, restartGains, restartStep, restartable, restartsInFlight, sameDraft, traceState, tracingGuide, waiting, apmStatus, APM_STATUSES, type ApmStatus, type ApmChoice, type ApmRow, type TraceService, type TraceState } from "../domain/observabilityApm.ts";
import { Paged } from "../components/Pager.tsx";
import type { ApmScope } from "../domain/observabilityHosts.ts";
import { setupLink } from "../domain/observabilitySetupCatalog.ts";

const APPLY_NOTE = {
  default: "",
  applied: "Applied by the cluster",
  waiting: "Waiting for the cluster to apply it (within a minute)",
  unsupported: "Applies once the cluster's agent is updated to 0.17 or later",
} as const;

const CHOICES: ApmChoice[] = ["auto", "java", "nodejs", "python", "dotnet", "off"];
/** The guide for one service, in a new tab so an unsaved choice here is kept. */
function guideLink(service: string, lang: string): string {
  const here = new URLSearchParams(window.location.search);
  const kept = ["workspace", "ws"].flatMap((k) => { const v = here.get(k); return v ? [[k, v]] : []; });
  return setupLink("apm-sdk", undefined, { ...Object.fromEntries(kept), "f.instrument": JSON.stringify({ service, lang }) });
}

const choiceLabel = (c: ApmChoice) => c === "auto" ? "Detect" : c === "off" ? "Off" : LANGUAGE_LABELS[c];

/** scope: the namespaces of each cluster the chosen workspace or project holds (null: all); only what shows narrows, never the saved choice. */
export function ApmTab({ api, clusters, tick, scope = null }: { api: ObservabilityApi; clusters: ObsAgentCluster[]; tick: number; scope?: ApmScope }) {
  const running = clusters.filter((c) => c.desired_state === "run");
  const [cluster, setCluster] = useState(() => running[0]?.cluster ?? "");
  const [data, setData] = useState<ObsAgentApm | null>(null);
  const [error, setError] = useState("");
  const [draftNs, setDraftNs] = useState<string[] | null>(null);
  const [draftOver, setDraftOver] = useState<Record<string, string> | null>(null);
  const [saving, setSaving] = useState(false);
  // The workloads the dialog asks to restart: one ("Restart now") or all that wait.
  const [restarting, setRestarting] = useState<ApmRow[] | null>(null);
  // Restarted from this page, so their roll-out can be followed.
  const [requested, setRequested] = useState<ReadonlySet<string>>(new Set());
  const [notice, setNotice] = useState("");
  const [filter, setFilter] = useState("");
  const [status, setStatus] = useState<ApmStatus | null>(null);
  // The cluster's traced services over the last hour, to show which instrumented workloads report.
  const [services, setServices] = useState<TraceService[] | null>(null);
  const [issues, setIssues] = useState<ObsContainerIssue[]>([]);

  useEffect(() => { if ((!cluster || !running.some((c) => c.cluster === cluster)) && running[0]) setCluster(running[0].cluster); }, [cluster, running]);
  const load = useCallback(() => {
    if (!cluster) return;
    api.agentApm(cluster).then((next) => { setData(next); setError(""); }, (err: Error) => setError(err.message));
  }, [api, cluster]);
  useEffect(() => { load(); }, [load, tick]);
  // Cleared only when the cluster changes: a refresh keeps the last answer on
  // screen until the next arrives, so cells and the crash notice do not blink.
  useEffect(() => { setServices(null); setIssues([]); }, [cluster]);
  useEffect(() => {
    if (!cluster) return;
    let live = true;
    const mine = api.workspaces().then((ws) => ws.workspaces.filter((w) => w.cluster === cluster));
    mine
      .then((list) => Promise.all(list.map((w) => api.overview(w.cluster, w.project, "1h").then((o) => o.services, () => []))))
      .then((lists) => { if (live) setServices(lists.flat()); }, () => undefined);
    // Containers crashing on start, so a restart is not offered blind.
    mine
      .then((list) => Promise.all(list.map((w) => api.kubernetes(w.cluster, w.project, "1h").then((k) => k.issues, () => []))))
      .then((lists) => { if (live) setIssues(lists.flat()); }, () => undefined);
    return () => { live = false; };
  }, [api, cluster, tick]);
  const following = !!data && restartsInFlight(data, data ? apmRows(data, data.policy.namespaces, data.policy.overrides) : [], requested);
  useEffect(() => {
    if (!following) return;
    const timer = window.setInterval(load, 5000);
    return () => window.clearInterval(timer);
  }, [following, load]);
  useEffect(() => { setDraftNs(null); setDraftOver(null); setData(null); setRequested(new Set()); setNotice(""); }, [cluster]);

  const namespaces = draftNs ?? data?.policy.namespaces ?? [];
  const overrides = draftOver ?? data?.policy.overrides ?? {};
  const inScope = scope?.get(cluster) ?? null;
  const allRows = useMemo(() => data ? apmRows(data, namespaces, overrides) : [], [data, namespaces, overrides]);
  const rows = useMemo(() => inScope ? allRows.filter((r) => inScope.includes(r.namespace)) : allRows, [allRows, inScope]);
  const offered = useMemo(() => { const all = data ? apmNamespaces(data, namespaces) : []; return inScope ? all.filter((ns) => inScope.includes(ns)) : all; }, [data, namespaces, inScope]);
  const dirty = !!data && !sameDraft(data.policy, namespaces, overrides);

  if (!running.length) return <div className="agent-install-card"><p>No running cluster reports to this hub yet.</p></div>;

  const toggle = (ns: string, on: boolean) => setDraftNs(on ? [...namespaces, ns] : namespaces.filter((n) => n !== ns));
  const choose = (key: string, choice: ApmChoice) => setDraftOver({ ...overrides, [key]: choice });
  const save = () => {
    setSaving(true);
    api.setAgentApm(cluster, namespaces, cleanOverrides(overrides))
      .then(() => { setDraftNs(null); setDraftOver(null); load(); }, (err: Error) => setError(err.message))
      .finally(() => setSaving(false));
  };
  const restart = (list: ApmRow[]) => {
    setSaving(true); setError("");
    api.restartApmWorkloads(cluster, list)
      .then(() => {
        setRequested((was) => new Set([...was, ...list.map((r) => r.key)]));
        setNotice(list.length === 1
          ? `Restart of ${list[0].name} requested. The agent restarts it within about 30 seconds, then its pods are replaced one by one.`
          : `Restart of ${list.length} workloads requested. The agent restarts them one after another, about 30 seconds apart.`);
        setRestarting(null); load();
      }, (err: Error) => setError(err.message))
      .finally(() => setSaving(false));
  };

  const apply = data ? APPLY_NOTE[apmApplyState(data.policy, data.applied_revision)] : "";
  const statusOf = new Map(rows.map((r) => [r.key, apmStatus(r, traceState(r, services))]));
  const statusCounts = rows.reduce((m, r) => m.set(statusOf.get(r.key)!, (m.get(statusOf.get(r.key)!) ?? 0) + 1), new Map<ApmStatus, number>());
  const shown = rows.filter((r) => (!filter || `${r.namespace}/${r.name}`.includes(filter.trim().toLowerCase())) && (!status || statusOf.get(r.key) === status));
  const candidates = data ? restartCandidates(data, rows, requested) : [];
  const crashing = crashingRows(rows, issues);
  const inFlight = !!data && restartsInFlight(data, rows, requested);
  const steps = data ? rows.map((r) => restartStep(data, r, requested)) : [];
  const count = (step: string) => steps.filter((x) => x?.step === step).length;

  return <div className="agent-install-card agent-apm">
    <div className="agent-clusters-head">
      <div>
        <h3>APM</h3>
        <p>Turn APM on for a namespace and its applications send traces with exceptions and stack traces, without a change to their image or manifest.
          A pod with its own OpenTelemetry SDK is left as it is, a Datadog tracer is pointed at Artemis, and every other application gets OpenTelemetry's
          instrumentation for its language. New pods get it; running pods keep what they have until they restart.</p>
      </div>
      <label className="agent-apm-cluster">Cluster
        <select value={cluster} onChange={(e) => setCluster(e.target.value)}>{running.map((c) => <option key={c.cluster} value={c.cluster}>{c.cluster}</option>)}</select>
      </label>
    </div>
    {error && <div className="notice error">{error}</div>}
    {!data ? <Skeleton lines={4} /> : <>
      {data.webhook && <div className="notice error">The cluster's admission webhook does not run: {data.webhook}. New pods start without APM.
        {apmChartOff(data.webhook) && <>
          <p>An updated agent image does not add the webhook: its Service, certificate and permissions come with the chart (0.17.0 or newer). Upgrade the release with APM on, keeping its values:</p>
          <pre className="agent-install-command" tabIndex={0} aria-label="Command that turns APM on"><code>{apmEnableCommand(AGENT_CHART)}</code></pre>
          <p>The warning clears within a minute. No pod changes until a namespace is turned on below.</p>
        </>}
      </div>}
      {!data.detected_read && <div className="notice">Detected languages could not be read just now; workloads with a language chosen below are still instrumented.</div>}
      <fieldset className="agent-apm-namespaces">
        <legend>Namespaces with APM</legend>
        <div className="agent-apm-ns-grid">{offered.map((ns) => <label key={ns}>
          <input type="checkbox" checked={namespaces.includes(ns)} disabled={saving} onChange={(e) => toggle(ns, e.target.checked)} /> {ns}
        </label>)}</div>
        {!offered.length && <p className="muted">The agents have not reported any namespace of this cluster yet.</p>}
      </fieldset>
      <div className="agent-apm-save">
        <button type="button" className="btn btn-primary" disabled={!dirty || saving} onClick={save}>Save</button>
        {dirty && <button type="button" className="btn btn-secondary" disabled={saving} onClick={() => { setDraftNs(null); setDraftOver(null); }}>Discard changes</button>}
        {!dirty && apply && <small className="muted">{apply}</small>}
      </div>
      {namespaces.length > 0 && <>
        <p role="status" className={notice ? "notice" : "obs-sr-only"}>{notice}</p>
        {crashing.length > 0 && <details className="notice error agent-apm-crashing">
          <summary>{crashing.length === 1 ? "1 workload crashes" : `${crashing.length} workloads crash`} on start (CrashLoopBackOff). Fix the cause before restarting others.</summary>
          <p>{crashing.map((c) => `${c.row.name} (${c.row.namespace})`).join(", ")}.</p>
          <p>The container's logs say why. If the cause is shared, such as a secret or Key Vault value its neighbours also read, every pod restarted here crashes the same way.</p>
        </details>}
        <div className="agent-apm-filter">
          <div className="agent-apm-search">
            <input type="search" placeholder="Filter workloads" value={filter} onChange={(e) => setFilter(e.target.value)} aria-label="Filter workloads" />
            <div className="obs-state-pills" role="group" aria-label="Workload status">
              {APM_STATUSES.filter(([id]) => statusCounts.get(id) || status === id).map(([id, label, dot]) => { const on = status === id;
                return <button key={id} type="button" aria-pressed={on} className={`obs-state-pill${on ? " is-on" : ""}`} onClick={() => setStatus(on ? null : id)}>
                  <span className={`obs-health-dot is-${dot}`} aria-hidden="true" />{label}<span className="obs-state-count">{statusCounts.get(id) ?? 0}</span></button>; })}
            </div>
          </div>
          <div className="agent-apm-restart-all">
            {inFlight && <span className="agent-apm-progress"><span className="obs-spinner" aria-hidden="true" />
              {[count("sent") && "1 restarting", count("queued") && `${count("queued")} queued`, count("rolling") && `${count("rolling")} rolling out`].filter(Boolean).join(" · ") || "Restarting"}</span>}
            {candidates.length > 1 && <button type="button" className="btn btn-secondary obs-btn-sm" disabled={saving} onClick={() => setRestarting(candidates)}>Restart all that wait ({candidates.length})</button>}
          </div>
        </div>
        {!shown.length && rows.length > 0 ? <p className="muted">No workload matches this filter.</p> : !shown.length ? <p className="muted">No workload found in these namespaces yet. The agents report languages within a few minutes of a pod starting.</p> :
        <Paged rows={shown} reset={`${filter}|${status ?? ""}`}>{(page, pager) => <><div className="table-wrap"><table className="agent-apm-table">
          {/* Fixed widths: the live refresh changes cells (traces, restarts) and must not move the columns. */}
          <colgroup><col className="is-workload" /><col className="is-detected" /><col className="is-language" /><col /><col className="is-pods" /><col className="is-traces" /><col className="is-actions" /></colgroup>
          <thead><tr><th>Workload</th><th>Detected</th><th>Language</th><th>Next pod gets</th><th>Pods</th><th>Traces <small className="muted">(1h)</small></th><th aria-label="Actions" /></tr></thead>
          <tbody>{page.map((r) => {
            const wait = waiting(r);
            const trace = traceState(r, services);
            const guide = tracingGuide(r, trace?.state === "receiving");
            return <tr key={r.key}>
              <td><strong>{r.name}</strong><small className="muted obs-block">{r.namespace} · {r.kind}</small></td>
              <td>{r.detected.length ? r.detected.map((l) => LANGUAGE_LABELS[l] ?? l).join(", ") : <span className="muted">—</span>}</td>
              <td><select value={r.choice} disabled={saving} aria-label={`Language of ${r.name}`} onChange={(e) => choose(r.key, e.target.value as ApmChoice)}>
                {CHOICES.map((c) => <option key={c} value={c}>{choiceLabel(c)}</option>)}
              </select></td>
              <td>{actionText(r, trace?.state === "receiving")}{guide && <a className="obs-link obs-block" href={guideLink(r.name, guide)} target="_blank" rel="noopener" aria-label={`Add tracing steps for ${r.name} (new tab)`}>Add tracing steps</a>}</td>
              <td title={wait > 0 ? `${wait} pod${wait === 1 ? "" : "s"} wait${wait === 1 ? "s" : ""} for a restart to get APM` : undefined}>{r.pods === null ? "—" : !restartGains(r) ? r.pods : <>{r.current}/{r.pods}{wait > 0 && <span className="muted"> · {wait} to restart</span>}</>}</td>
              <td><TraceCell state={trace} /></td>
              <td className="agent-install-actions"><RestartCell step={data && restartStep(data, r, requested)} wait={wait} restartable={restartable(r.kind)} disabled={saving} onRestart={() => setRestarting([r])} /></td>
            </tr>;
          })}</tbody>
        </table></div>{pager}</>}</Paged>}
      </>}
    </>}
    {restarting && <RestartDialog list={restarting} busy={saving} onCancel={() => { if (!saving) setRestarting(null); }} onConfirm={() => restart(restarting)} />}
  </div>;
}

/** Whether the workload's traces arrive, once it is instrumented. */
function TraceCell({ state }: { state: TraceState }) {
  if (!state) return <span className="muted">—</span>;
  if (state.state === "receiving") return <span className="obs-chip is-ok">{state.rps !== null ? `${state.rps < 1 ? state.rps.toFixed(2) : Math.round(state.rps)} req/s` : "receiving"}</span>;
  if (state.state === "waiting") return <span className="muted">after restart</span>;
  return <span title="Instrumented pods run, but no traced request reached Artemis in the last hour: the app may be idle, or its traces cannot reach the agent on its node."><span className="obs-chip is-warn">no traces</span></span>;
}

/** The last cell of a workload: its restart's progress, or the button to start one. */
function RestartCell({ step, wait, restartable, disabled, onRestart }: { step: ReturnType<typeof restartStep> | null; wait: number; restartable: boolean; disabled: boolean; onRestart: () => void }) {
  if (step?.step === "sent") return <span className="agent-apm-progress" title="Sent to the cluster's agent, which restarts it within about 30 seconds"><span className="obs-spinner" aria-hidden="true" />Restarting…</span>;
  if (step?.step === "queued") return <span className="agent-apm-progress is-muted" title="Restarts after the ones before it">Queued, #{step.position}</span>;
  if (step?.step === "failed") return <span className="agent-apm-failed">
    <span className="agent-apm-failed-head"><span className="obs-chip is-bad">Restart failed</span>
      {restartable && <button type="button" className="btn btn-secondary obs-btn-sm" disabled={disabled} onClick={onRestart}>Retry</button>}</span>
    <small className="obs-block" title={step.message}>{step.message}</small>
  </span>;
  if (step?.step === "rolling") return <span className="agent-apm-progress" title="New pods with APM are replacing the old ones; the agent reports every minute"><span className="obs-spinner" aria-hidden="true" />Rolling out</span>;
  if (step?.step === "done") return <span className="obs-chip is-ok">Restarted</span>;
  if (wait > 0 && restartable) return <button type="button" className="btn btn-secondary obs-btn-sm" disabled={disabled} onClick={onRestart}>Restart now</button>;
  return null;
}

function RestartDialog({ list, busy, onCancel, onConfirm }: { list: ApmRow[]; busy: boolean; onCancel: () => void; onConfirm: () => void }) {
  const one = list.length === 1 ? list[0] : null;
  const pods = list.reduce((n, r) => n + (r.pods ?? 0), 0);
  const title = one ? `Restart ${one.name}?` : `Restart ${list.length} workloads?`;
  return <Dialog label={title} onClose={onCancel}>
    <div className="modal-header">
      <h3>{title}</h3>
      <button type="button" className="modal-close-btn" aria-label="Close" disabled={busy} onClick={onCancel}><Icon name="close" /></button>
    </div>
    <div className="modal-body">
      <p>The cluster rolls {one ? "its" : "their"} pods one by one, as <code>kubectl rollout restart</code> does, so the new pods get APM now instead of at the next deploy.{one ? "" : " The agent restarts one workload about every 30 seconds."}</p>
      {one ? <p>{one.kind} <strong>{one.namespace}/{one.name}</strong>, {one.pods} pod{one.pods === 1 ? "" : "s"}.</p>
        : <><ul className="agent-apm-restart-list">{list.slice(0, 8).map((r) => <li key={r.key}><strong>{r.namespace}/{r.name}</strong> <span className="muted">{r.kind} · {r.pods ?? 0} pod{r.pods === 1 ? "" : "s"}</span></li>)}</ul>
          {list.length > 8 && <p className="muted">and {list.length - 8} more.</p>}
          <p className="muted">{pods} pods in all.</p></>}
    </div>
    <div className="modal-footer">
      <button className="btn btn-secondary" type="button" disabled={busy} onClick={onCancel}>Cancel</button>
      <button className="btn btn-primary" type="button" disabled={busy} aria-busy={busy} onClick={onConfirm}>
        {busy && <span className="obs-spinner is-on-primary" aria-hidden="true" />}{busy ? "Requesting…" : one ? "Restart" : `Restart ${list.length}`}</button>
    </div>
  </Dialog>;
}
