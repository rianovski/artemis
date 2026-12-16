// Manage Observability: the install command for a cluster's Artemis Sensor (made
// when a cluster is added to a workspace) and the list of install tokens
// (shown under Clusters, where a cluster is paused, updated or removed).
import { useCallback, useEffect, useState } from "react";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import { observabilityApi, type ObsEnrollToken, type ObservabilityApi } from "../api/observability.ts";
import "../styles/agent-install.css";

export const AGENT_CHART = "oci://registry.example.com/artemis/charts/artemis-sensor";
export const VALIDITY_DAYS = [90, 180, 365];
// What the install command can switch. Metrics, logs and Kubernetes state are always on.
// `flag` is the --set that moves a feature away from the chart's default.
const FEATURES = [
  { id: "traces", label: "eBPF traces", hint: "Network-level traces of every pod, no code change. Uses more memory on each node; an EDR such as Cortex XDR can kill it. Traces with exceptions and stack traces are turned on per namespace in the APM tab instead.", on: false, flag: "agent.ebpfApm=true" },
  { id: "flows", label: "Network flows", hint: "Which workloads talk to which.", on: true, flag: "agent.rust.flows=off" },
  { id: "runtime", label: "Runtime security", hint: "Process start and exit events.", on: true, flag: "agent.modules.tetragon=false" },
  { id: "interpreter", label: "Interpreter profiling", hint: "Profiles of Java, Python, Node and similar. Its 222 MB image slows the first install on a slow link. Other processes are profiled either way.", on: true, flag: "agent.modules.profiling=false" },
] as const;
export type FeatureId = (typeof FEATURES)[number]["id"];
export const DEFAULT_FEATURES = Object.fromEntries(FEATURES.map((f) => [f.id, f.on])) as Record<FeatureId, boolean>;
type TokenState = "Waiting" | "Installed" | "Revoked" | "Expired";

/** `project` is the label the cluster's pods report under when it is not the cluster's own name. */
export function agentInstallCommand(cluster: string, token: string, features: Record<FeatureId, boolean> = DEFAULT_FEATURES, project = "") {
  return [
    "helm upgrade --install artemis-sensor \\",
    `  ${AGENT_CHART} \\`,
    "  -n artemis --create-namespace \\",
    `  --set agent.clusterName=${cluster} \\`,
    ...(project && project !== cluster ? [`  --set agent.project=${project} \\`] : []),
    ...FEATURES.filter((f) => features[f.id] !== f.on).map((f) => `  --set ${f.flag} \\`),
    // The APM webhook (chart 0.17.0+, off by the chart's default). It changes
    // no pod until a namespace is turned on in the APM tab and lets pods start
    // if it fails, so every install has it.
    "  --set apm.enabled=true \\",
    `  --set enroll.token=${token}`,
  ].join("\n");
}

export function agentTokenState(token: ObsEnrollToken, now = Date.now()): TokenState {
  if (token.revoked_at) return "Revoked";
  if (token.used_at) return "Installed";
  return new Date(token.expires_at).getTime() < now ? "Expired" : "Waiting";
}

export function CommandBlock({ cluster, command }: { cluster: string; command: string }) {
  const [copied, setCopied] = useState(false);
  function copy() {
    void navigator.clipboard?.writeText(command).then(() => {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    });
  }
  return <div className="agent-install-result">
    <div className="agent-install-result-head">
      <div><h3>Command for {cluster}</h3><p>Copy it now. The token is not shown again.</p></div>
      <button className="btn btn-primary" type="button" onClick={copy}><Icon name={copied ? "check" : "clipboard"} />{copied ? "Copied" : "Copy command"}</button>
    </div>
    <pre className="agent-install-command" tabIndex={0} aria-label="Install command"><code>{command}</code></pre>
    <p className="agent-install-after">The cluster appears on the Clusters and Health tabs within a few minutes of the install finishing; turn on APM for its namespaces in the APM tab.</p>
  </div>;
}

/** The agent features an install command switches; metrics, logs and Kubernetes state are always on. */
export function AgentFeatures({ value, onChange }: { value: Record<FeatureId, boolean>; onChange: (next: Record<FeatureId, boolean>) => void }) {
  return <details className="agent-install-features">
    <summary>Agent features <span className="muted">({FEATURES.filter((f) => value[f.id]).map((f) => f.label).join(", ") || "metrics and logs only"})</span></summary>
    <p>Metrics, logs and Kubernetes state are always on.</p>
    {FEATURES.map((f) => <label key={f.id}>
      <input type="checkbox" checked={value[f.id]} onChange={(event) => onChange({ ...value, [f.id]: event.target.checked })} />
      <span><strong>{f.label}</strong><small>{f.hint}</small></span>
    </label>)}
  </details>;
}

/**
 * Install tokens, one per install command made. Only a token nobody has used
 * is revoked here: an installed cluster is removed from its row in Clusters.
 */
export function InstallTokens({ api = observabilityApi, tick }: { api?: ObservabilityApi; tick?: number }) {
  const [tokens, setTokens] = useState<ObsEnrollToken[] | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [open, setOpen] = useState(false);
  const refresh = useCallback(() => api.enrollTokens().then((next) => { setTokens(next); setError(""); }, (err: Error) => setError(err.message)), [api]);
  useEffect(() => { void refresh(); }, [refresh, tick]);

  function revoke(token: ObsEnrollToken) {
    setBusy(true);
    api.revokeEnrollToken(token.id).then(refresh, (err: Error) => setError(err.message)).finally(() => setBusy(false));
  }

  const waiting = (tokens ?? []).filter((t) => agentTokenState(t) === "Waiting");
  return <section className="agent-install-card agent-install-history" aria-labelledby="agent-install-tokens">
    <div className="agent-clusters-head">
      <div>
        <h3 id="agent-install-tokens">Install tokens</h3>
        <p>An install command is made when a cluster is added to a workspace (Setup › Kubernetes cluster). Its token works once and expires after 24 hours.
          {waiting.length > 0 && <> <strong>{waiting.length} waiting</strong> for its command to be run.</>}</p>
      </div>
      {tokens && tokens.length > 0 && <button type="button" className="btn btn-secondary obs-btn-sm" onClick={() => setOpen((v) => !v)}>{open ? "Hide tokens" : `Show tokens (${tokens.length})`}</button>}
    </div>
    {error && <div className="notice error">{error}</div>}
    {!tokens ? !error && <Skeleton lines={2} /> : !tokens.length ? <p className="muted">No token has been created yet.</p> : open &&
    <div className="table-wrap"><table>
      <thead><tr><th>Cluster</th><th>Status</th><th>Created by</th><th>Created</th><th>Validity</th><th>Certificate until</th><th aria-label="Actions" /></tr></thead>
      <tbody>{tokens.map((token) => {
        const state = agentTokenState(token);
        return <tr key={token.id}>
          <td className="agent-install-cluster">{token.cluster}</td>
          <td><span className={`agent-install-state is-${state.toLowerCase()}`}>{state}</span></td>
          <td>{token.created_by || "—"}</td>
          <td>{new Date(token.created_at).toLocaleString()}</td>
          <td>{token.validity_days} days</td>
          <td>{token.cert_not_after ? new Date(token.cert_not_after).toLocaleDateString() : "—"}</td>
          <td className="agent-install-actions">{state === "Waiting"
            ? <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => revoke(token)}>Revoke</button>
            : state === "Installed" ? <small className="muted">Remove it in the table above</small> : null}</td>
        </tr>;
      })}</tbody>
    </table></div>}
  </section>;
}
