// Manage Observability › Hosts (phase 18): the Artemis Sensor on Linux VMs (with
// or without Docker) and Windows Servers (IIS). Hosts are enrolled in groups:
// one hosts token installs every host of a group until it expires, each host
// with its own certificate. A group is paused, updated or removed like a
// cluster; its hosts update themselves to the newest host package.
import { useEffect, useState } from "react";
import { Dialog } from "../components/Dialog.tsx";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsAgentAction, ObsAgentCluster, ObsAgentClusters, ObsAgentHost, ObservabilityApi } from "../api/observability.ts";
import { agentClusterStatus } from "../domain/observabilityAgents.ts";
import { isHostGroup, linuxApmValue, linuxInstallCommand, linuxOfflineCommand, windowsInstallCommand, windowsOfflineCommand } from "../domain/observabilityHosts.ts";
import { useNow } from "./observabilityLive.tsx";
import { setupLink } from "../domain/observabilitySetupCatalog.ts";

const STATUS_CLASS: Record<string, string> = {
  Running: "is-installed", Updating: "is-waiting", Pausing: "is-waiting", Resuming: "is-waiting", Paused: "is-paused",
  Removing: "is-waiting", Removed: "is-removed", "Not reporting": "is-bad", "No controller": "",
};

function ago(iso: string | null, now: number): string {
  if (!iso) return "never";
  const s = Math.max(0, Math.round((now - new Date(iso).getTime()) / 1000));
  if (s < 90) return `${s}s ago`;
  if (s < 5400) return `${Math.round(s / 60)}m ago`;
  if (s < 172800) return `${Math.round(s / 3600)}h ago`;
  return `${Math.round(s / 86400)}d ago`;
}

function hostStatus(h: ObsAgentHost, pollSeconds: number, now: number): string {
  if (!h.last_seen_at) return "Not installed yet";
  if (now - new Date(h.last_seen_at).getTime() > 3 * pollSeconds * 1000) return "Not reporting";
  if (h.state === "paused") return "Paused";
  return h.state === "updating" ? "Updating" : "Running";
}

function download(api: ObservabilityApi, os: "linux" | "windows", version: string, onError: (message: string) => void, onDone: () => void) {
  api.hostPackage(os).then((blob) => {
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `artemis-sensor-${os}-${version || "latest"}.tar.gz`;
    a.click();
    window.setTimeout(() => URL.revokeObjectURL(url), 10_000);
  }, (err: Error) => onError(err.message)).finally(onDone);
}

function Command({ title, command }: { title: string; command: string }) {
  const [copied, setCopied] = useState(false);
  return <div className="agent-install-result">
    <div className="agent-install-result-head">
      <div><h3>{title}</h3></div>
      <button className="btn btn-secondary" type="button" onClick={() => {
        void navigator.clipboard?.writeText(command).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 2000); });
      }}><Icon name={copied ? "check" : "clipboard"} />{copied ? "Copied" : "Copy"}</button>
    </div>
    <pre className="agent-install-command" tabIndex={0} aria-label={title}><code>{command}</code></pre>
  </div>;
}

/** After a host group's token is made: the one line per OS, and the package for hosts that cannot reach Artemis Insight. */
export function HostInstallCommands({ api, os, group, token, project, env }: { api: ObservabilityApi; os: "linux" | "windows"; group: string; token: string; project: string; env: string }) {
  const [version, setVersion] = useState("");
  const [downloading, setDownloading] = useState(false);
  const [error, setError] = useState("");
  const [tracePools, setTracePools] = useState(false);
  const [units, setUnits] = useState("");
  const apm = os === "windows" ? (tracePools ? "all" : "") : units;
  const badUnits = os === "linux" && units.trim() !== "" && !linuxApmValue(units);
  useEffect(() => { api.agentClusters().then((r) => setVersion(r.host_latest?.version ?? ""), () => undefined); }, [api]);
  return <>
    {os === "windows"
      ? <p>Run this line on each Windows Server (2016 or later) in PowerShell run as administrator. It downloads the agent with this token, installs it as a Windows service and starts it. The token installs any number of servers until it expires and is not shown again.</p>
      : <p>Run this line on each VM as root. It downloads the agent with this token, installs it as a systemd service and starts it. The token installs any number of VMs until it expires and is not shown again.</p>}
    <fieldset className="agent-install-features">
      <legend>Tracing (APM)</legend>
      {os === "windows"
        ? <label><input type="checkbox" checked={tracePools} onChange={(event) => setTracePools(event.target.checked)} />
          <span><strong>Also trace the IIS applications</strong><small className="muted">Every application pool that serves an application (.NET Framework 4.6.2+ or .NET 6+), under the pool's name. Each pool is recycled once at install; no iisreset.</small></span></label>
        : <label className="agent-install-apm-units"><span><strong>Also trace these services</strong><small className="muted">systemd unit = language (java, nodejs, python or dotnet), comma between them. Each restarts once at install. Leave empty for none.</small></span>
          <input value={units} onChange={(event) => setUnits(event.target.value)} placeholder="orders.service=java, billing.service=nodejs" aria-invalid={badUnits} />
          {badUnits && <small className="obs-field-error">Write each as unit=language, e.g. orders.service=java</small>}</label>}
    </fieldset>
    <Command title={os === "windows" ? "Windows Server (PowerShell)" : "Linux VM (shell)"} command={os === "windows" ? windowsInstallCommand(window.location.origin, group, token, project, env, apm) : linuxInstallCommand(window.location.origin, group, token, project, env, apm)} />
    <details className="agent-install-offline">
      <summary>{os === "windows" ? "Server" : "VM"} cannot reach {window.location.host}?</summary>
      <p>Download the package, copy it to the host and run the line below in the unpacked folder.</p>
      <div className="agent-clusters-actions">
        <button type="button" className="btn btn-secondary" disabled={!version || downloading}
          onClick={() => { setDownloading(true); setError(""); download(api, os, version, setError, () => setDownloading(false)); }}>
          <Icon name="download" />{downloading ? "Downloading…" : os === "linux" ? "Linux package" : "Windows package"}
        </button>
      </div>
      {error && <div className="notice error">{error}</div>}
      <Command title="Offline install" command={os === "windows" ? windowsOfflineCommand(group, token, project, env, version, apm) : linuxOfflineCommand(group, token, project, env, version, apm)} />
    </details>
    <p className="agent-install-after">Each host shows under Hosts within a minute of its install.</p>
  </>;
}

export function HostsTab({ api, data, error, busy, onAction, onChanged }: {
  api: ObservabilityApi; data: ObsAgentClusters | null; error: string; busy: boolean;
  onAction: (group: string, action: ObsAgentAction) => void;
  onChanged: () => void;
}) {
  const [removing, setRemoving] = useState<ObsAgentCluster | null>(null);
  const [note, setNote] = useState("");
  const now = useNow(1000);
  if (error && !data) return <div className="notice error">{error}</div>;
  if (!data) return <Skeleton lines={4} />;
  const version = data.host_latest?.version ?? "";
  const groups = data.clusters.filter((c) => isHostGroup(c) && c.desired_state !== "removed");

  function forget(group: string, host: string) {
    api.forgetAgentHost(group, host).then(onChanged, (err: Error) => setNote(err.message));
  }

  return <div className="agent-install-card agent-install-history">
    <div className="agent-clusters-head">
      <div>
        <h3>Hosts</h3>
        <p>Linux VMs (with or without Docker) and Windows Servers running IIS. Each host sends its metrics, logs (journal, files, Docker containers, IIS request logs, the Windows Event Log) and SDK traces, and asks for its instructions every {data.poll_seconds} seconds. Hosts update themselves to the newest package unless automatic updates are off.</p>
      </div>
      <div className="agent-clusters-latest">
        <p>Latest host package <strong>{version || "not published"}</strong></p>
        <div className="agent-clusters-actions">
          <a className="btn btn-primary" href={setupLink("hosts")}><Icon name="plus" />Add hosts</a>
        </div>
      </div>
    </div>
    {note && <div className="notice error">{note}</div>}
    {!groups.length ? <p>No host group yet. Add hosts puts them in an application of a workspace and gives the one-line install for Windows and Linux.</p> : groups.map((g) => {
      const status = agentClusterStatus(g, data.poll_seconds, now);
      const hosts = g.hosts ?? [];
      return <section key={g.cluster} className="agent-host-group" aria-label={`Host group ${g.cluster}`}>
        <div className="agent-clusters-head">
          <div>
            <h4 className="agent-install-cluster">{g.cluster} <span className={`agent-install-state ${STATUS_CLASS[status] ?? ""}`}>{status}</span></h4>
            <small className="muted">{hosts.length} host{hosts.length === 1 ? "" : "s"}{g.message ? ` · ${g.message.replace(/https?:\/\/\S+/g, "the hub")}` : ""}</small>
          </div>
          <div className="agent-clusters-actions">
            <label className="agent-clusters-auto">
              <input type="checkbox" checked={g.auto_update} disabled={busy} onChange={(e) => onAction(g.cluster, e.target.checked ? "auto-update-on" : "auto-update-off")} />
              <span>Automatic updates</span>
            </label>
            {version && hosts.some((h) => h.version && h.version !== version) && g.update_to !== version &&
              <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => onAction(g.cluster, "update")}>Update to {version}</button>}
            {g.desired_state === "paused"
              ? <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => onAction(g.cluster, "resume")}>Resume</button>
              : <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => onAction(g.cluster, "pause")}>Pause</button>}
            <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => setRemoving(g)}>Remove</button>
          </div>
        </div>
        {!hosts.length ? <p className="muted">No host has installed with this group's token yet.</p> :
        <div className="table-wrap"><table>
          <thead><tr><th>Host</th><th>Status</th><th>OS</th><th>Version</th><th>Runs</th><th>Last report</th><th aria-label="Actions" /></tr></thead>
          <tbody>{hosts.map((h) => {
            const s = hostStatus(h, data.poll_seconds, now);
            const runs = [h.docker && "Docker", h.iis && `IIS (${h.iis_sites.length} site${h.iis_sites.length === 1 ? "" : "s"})`].filter(Boolean).join(", ");
            return <tr key={h.name}>
              <td className="agent-install-cluster">{h.name}</td>
              <td><span className={`agent-install-state ${STATUS_CLASS[s] ?? ""}`}>{s}</span>{h.message && <small className="muted obs-block">{h.message.replace(/https?:\/\/\S+/g, "the hub")}</small>}</td>
              <td>{h.os ? <>{h.os === "windows" ? "Windows" : "Linux"}<small className="muted obs-block">{h.os_version}</small></> : "—"}</td>
              <td>{h.version || "—"}</td>
              <td title={h.iis_sites.join(", ")}>{runs || "—"}</td>
              <td data-no-flash>{ago(h.last_seen_at, now)}</td>
              <td className="agent-install-actions"><button className="btn btn-secondary obs-btn-sm" type="button" disabled={busy} title="Take a host that was shut down off the list"
                onClick={() => forget(g.cluster, h.name)}>Forget</button></td>
            </tr>;
          })}</tbody>
        </table></div>}
      </section>;
    })}
    {removing && <Dialog label={`Remove ${removing.cluster}`} onClose={() => { if (!busy) setRemoving(null); }}>
      <div className="modal-header">
        <h3>Remove the agents from {removing.cluster}?</h3>
        <button type="button" className="modal-close-btn" aria-label="Close" disabled={busy} onClick={() => setRemoving(null)}><Icon name="close" /></button>
      </div>
      <div className="modal-body">
        <p>Every host of the group stops its agent within a minute or two and keeps it stopped, and the hub refuses the group's certificates from now on. The files stay on the hosts; remove them with <code>install.sh --uninstall</code> or <code>install.ps1 -Uninstall</code>.</p>
        <p>Data already collected stays. This cannot be undone: installing again needs a new group.</p>
      </div>
      <div className="modal-footer">
        <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => setRemoving(null)}>Cancel</button>
        <button className="btn btn-danger" type="button" disabled={busy} onClick={() => { onAction(removing.cluster, "remove"); setRemoving(null); }}>Remove agents</button>
      </div>
    </Dialog>}
  </div>;
}
