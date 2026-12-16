import { useState, type FormEvent } from "react";
import { Dialog } from "../components/Dialog.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsGatusSourceInput, ObsSyntheticCheck, ObsSyntheticChecksState, ObsWorkspace } from "../api/observability.ts";
import { blankCheck, checkConditions } from "../domain/observabilitySynthetics.ts";
import { SidePanel } from "./observabilityKit.tsx";
import { LoadError, usePageData } from "./observabilityShared.tsx";

// Phase 17.1b/c: administrators add checks to the managed Gatus and connect
// a Gatus a team already runs. The hub's controller writes the checks to the
// managed Gatus within a minute; a connected Gatus is only read.

/** New check, Import of an external one (initial filled in), or Edit of a managed one (editing). */
export function CheckDialog({ initial, importing, editing, onSave, onClose }: { initial: ObsSyntheticCheck; importing?: string; editing?: boolean; onSave: (check: ObsSyntheticCheck) => Promise<void>; onClose: () => void }) {
  const [check, setCheck] = useState<ObsSyntheticCheck>(initial);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const set = (patch: Partial<ObsSyntheticCheck>) => setCheck((c) => ({ ...c, ...patch }));
  const https = check.url.trim().toLowerCase().startsWith("https://");

  async function submit(event: FormEvent) {
    event.preventDefault();
    setBusy(true); setError("");
    try {
      await onSave({ ...check, name: check.name.trim(), url: check.url.trim(), cert_min_days: https ? check.cert_min_days : 0 });
    } catch (err) { setError((err as Error).message); setBusy(false); }
  }

  const title = editing ? `Edit ${initial.name}` : importing ? "Import check" : "New check";
  const renamed = editing && check.name.trim() !== initial.name;
  return <Dialog label={title} className="obs-incident-dialog" onClose={() => { if (!busy) onClose(); }}>
    <h3>{title}</h3>
    {importing && <p className="muted">From {importing}. Once it runs here, its team can remove it from their Gatus.</p>}
    <form onSubmit={submit}>
      <fieldset disabled={busy} className="obs-page obs-editor">
        <label><span>Name</span><input required maxLength={63} pattern="[A-Za-z0-9][A-Za-z0-9 ._()\-]*" title="Letters, digits, spaces and . _ ( ) -" value={check.name} onChange={(e) => set({ name: e.target.value })} />
          {renamed && <small className="muted">Gatus keeps history by name: the new name starts a new history, and the old one stays under the old name.</small>}</label>
        <label><span>URL</span><input required type="url" maxLength={300} value={check.url} onChange={(e) => set({ url: e.target.value })} />
          <small className="muted">A host name under an allowed domain, on port 80, 443, 8080 or 8443. Hosts outside the internal network go through the proxy.</small>
        </label>
        <div className="obs-monitor-thresholds">
          <label><span>Every (seconds)</span><input required type="number" min="30" max="3600" step="1" value={check.interval_seconds} onChange={(e) => set({ interval_seconds: Number(e.target.value) })} /></label>
          <label><span>Respond within (ms)</span><input required type="number" min="100" max="60000" step="1" value={check.max_response_ms} onChange={(e) => set({ max_response_ms: Number(e.target.value) })} /></label>
          <label><span>Status</span>
            <select aria-label="Status" value={check.status_below} onChange={(e) => set({ status_below: Number(e.target.value) })}>
              <option value={300}>2xx</option><option value={400}>2xx or 3xx</option><option value={500}>below 500</option><option value={0}>any</option>
            </select>
          </label>
          <label><span>Certificate valid for (days)</span><input type="number" min="0" max="90" step="1" disabled={!https} value={https ? check.cert_min_days : 0} onChange={(e) => set({ cert_min_days: Number(e.target.value) })} /></label>
        </div>
        <div><span className="muted">Gatus conditions</span><ul className="obs-condition-list">{checkConditions(check).map((c) => <li key={c}><code>{c}</code></li>)}</ul></div>
        {error && <div className="notice error" role="alert">{error}</div>}
        <div className="button-row">
          <button type="submit" className="btn btn-primary" disabled={!check.name.trim() || !check.url.trim()}>{editing ? (busy ? "Saving…" : "Save") : importing ? "Import" : "Add check"}</button>
          <button type="button" className="btn btn-secondary" onClick={onClose}>Cancel</button>
        </div>
      </fieldset>
    </form>
  </Dialog>;
}

const groupsOf = (text: string) => text.split(",").map((g) => g.trim()).filter(Boolean);

/** The workspace's checks added here and its connected Gatus. `inline`: without its own panel, with
 * a New check button (Manage Observability › Setup). */
export function ManageChecks({ api, workspace, onClose, onChanged, inline = false }: { api: ObservabilityApi; workspace: Pick<ObsWorkspace, "cluster" | "project">; onClose: () => void; onChanged: () => void; inline?: boolean }) {
  const [adding, setAdding] = useState(false);
  const [tick, setTick] = useState(0);
  const { data, error } = usePageData<ObsSyntheticChecksState>(() => api.syntheticChecks(), [api, tick]);
  const [busy, setBusy] = useState("");
  const [problem, setProblem] = useState("");
  const [confirming, setConfirming] = useState("");
  const [editing, setEditing] = useState<ObsSyntheticCheck | null>(null);
  const [saved, setSaved] = useState("");
  const [source, setSource] = useState<ObsGatusSourceInput & { groupText: string }>({ name: "", url: "https://", token: "", cluster: workspace.cluster, project: workspace.project, groups: [], groupText: "" });
  const changed = () => { setTick((t) => t + 1); onChanged(); };

  async function act(key: string, run: () => Promise<unknown>) {
    setBusy(key); setProblem("");
    try { await run(); setConfirming(""); changed(); } catch (err) { setProblem((err as Error).message); } finally { setBusy(""); }
  }

  const mine = (data?.checks ?? []).filter((c) => c.cluster === workspace.cluster && c.project === workspace.project);
  const sources = (data?.sources ?? []).filter((s) => s.cluster === workspace.cluster && s.project === workspace.project);
  const applied = data && data.revision === data.applied_revision;
  const body = <>
    <div className="obs-page">
      {inline && <div className="button-row"><button type="button" className="btn btn-primary" onClick={() => setAdding(true)}>New check</button></div>}
      {error && <LoadError message={error} />}
      {!data && !error && <Skeleton lines={4} />}
      {problem && <div className="notice error" role="alert">{problem}</div>}
      <p role="status" className={saved ? "notice" : "obs-sr-only"}>{saved}</p>
      {data && <>
        <section className="obs-section">
          <div className="aira-analytics-section-heading"><div><h3>Added here</h3>
            <p className="muted">{applied ? "The managed Gatus runs this list, from PDC and DRC." : "Waiting for the hub to write the latest list to the managed Gatus (within a minute)."}</p></div></div>
          {!mine.length ? <p className="muted">No check added from here in this workspace yet.</p>
            : <ul className="obs-manage-list">{mine.map((c) => <li key={c.id}>
              <div><strong>{c.name}</strong> <code>{c.url}</code>
                <small className="muted">every {c.interval_seconds} s · {checkConditions(c).join(" · ")}{c.via_proxy ? " · through the proxy" : ""}{c.created_by ? ` · added by ${c.created_by}` : ""}</small>
                {confirming === `c${c.id}` && <Confirm what={`Stop checking ${c.name}? Its history stays; the managed Gatus drops it within a minute.`} label="Remove" busyLabel="Removing…" busy={busy === `c${c.id}`} disabled={!!busy}
                  onYes={() => void act(`c${c.id}`, () => api.deleteSyntheticCheck(c.id!))} onNo={() => setConfirming("")} />}</div>
              {confirming !== `c${c.id}` && <div className="obs-manage-actions">
                <button type="button" className="btn btn-secondary" disabled={!!busy} aria-label={`Edit ${c.name}`} onClick={() => { setSaved(""); setEditing(c); }}>Edit</button>
                <button type="button" className="btn btn-secondary" disabled={!!busy} aria-label={`Remove ${c.name}`} onClick={() => setConfirming(`c${c.id}`)}>Remove</button>
              </div>}
            </li>)}</ul>}
        </section>
        <section className="obs-section">
          <div className="aira-analytics-section-heading"><div><h3>Connected Gatus</h3>
            <p className="muted">A Gatus your team already runs: its checks show here read only, with an External Gatus badge. Import copies one into the managed Gatus.</p></div></div>
          {sources.length > 0 && <ul className="obs-manage-list">{sources.map((s) => <li key={s.id}>
            <div><strong>{s.name}</strong> <code>{s.url}</code>
              <small className="muted">{s.groups.length ? `groups ${s.groups.join(", ")}` : "every group"}{s.has_token ? " · with a token" : ""}{s.created_by ? ` · connected by ${s.created_by}` : ""}</small>
              {confirming === `s${s.id}` && <Confirm what={`Disconnect ${s.name}? Its checks leave Uptime Checks${s.has_token ? " and its saved token is deleted" : ""}; checks already imported stay.`} label="Disconnect" busyLabel="Disconnecting…" busy={busy === `s${s.id}`} disabled={!!busy}
                onYes={() => void act(`s${s.id}`, () => api.deleteGatusSource(s.id))} onNo={() => setConfirming("")} />}</div>
            {confirming !== `s${s.id}` && <button type="button" className="btn btn-secondary" disabled={!!busy} aria-label={`Disconnect ${s.name}`} onClick={() => setConfirming(`s${s.id}`)}>Disconnect</button>}
          </li>)}</ul>}
          <form onSubmit={(e) => { e.preventDefault(); void act("source", async () => {
            await api.addGatusSource({ name: source.name, url: source.url, token: source.token, cluster: workspace.cluster, project: workspace.project, groups: groupsOf(source.groupText) });
            setSource((s) => ({ ...s, name: "", url: "https://", token: "", groupText: "" }));
          }); }}>
            <fieldset disabled={!!busy} className="obs-page obs-editor">
              <h4>Connect a Gatus</h4>
              <label><span>Name</span><input required maxLength={63} pattern="[a-z0-9]([a-z0-9\-]*[a-z0-9])?" title="Lowercase letters, digits and dashes" value={source.name} onChange={(e) => setSource({ ...source, name: e.target.value })} /></label>
              <label><span>URL</span><input required type="url" maxLength={300} value={source.url} onChange={(e) => setSource({ ...source, url: e.target.value })} /></label>
              <label><span>Token (optional)</span><input type="password" autoComplete="off" maxLength={4096} value={source.token} onChange={(e) => setSource({ ...source, token: e.target.value })} />
                <small className="muted">Kept encrypted; never shown again.</small></label>
              <label><span>Groups (optional)</span><input maxLength={2000} placeholder="Every group" value={source.groupText} onChange={(e) => setSource({ ...source, groupText: e.target.value })} />
                <small className="muted">Comma-separated Gatus groups that belong to this workspace.</small></label>
              <div className="button-row"><button type="submit" className="btn btn-primary">{busy === "source" ? "Connecting…" : "Connect Gatus"}</button></div>
            </fieldset>
          </form>
        </section>
      </>}
    </div>
    {editing && <CheckDialog initial={editing} editing onClose={() => setEditing(null)} onSave={async (check) => {
      const done = await api.updateSyntheticCheck(editing.id!, { ...check, cluster: editing.cluster, project: editing.project });
      setEditing(null); setSaved(`${done.name} saved; the managed Gatus runs it within a minute.`); changed();
    }} />}
    {adding && <CheckDialog initial={blankCheck(workspace.cluster, workspace.project)} onClose={() => setAdding(false)} onSave={async (check) => {
      await api.addSyntheticCheck(check);
      setAdding(false); setSaved(`${check.name} is added; the managed Gatus runs it within a minute.`); changed();
    }} />}
  </>;
  if (inline) return body;
  return <SidePanel label="Manage uptime checks" wide={false} onClose={onClose} header={<div><small className="muted">Uptime Checks · {workspace.project || workspace.cluster}</small><h3 className="obs-panel-title">Manage checks</h3></div>}>
    {body}
  </SidePanel>;
}

/** An inline "are you sure" under a row, for removals that cannot be undone. */
export function Confirm({ what, label, busyLabel, busy, disabled, onYes, onNo }: { what: string; label: string; busyLabel: string; busy: boolean; disabled: boolean; onYes: () => void; onNo: () => void }) {
  return <div className="obs-confirm" role="group" aria-label={label}>
    <small>{what}</small>
    <div className="button-row">
      <button type="button" className="btn btn-danger" disabled={disabled} autoFocus onClick={onYes}>{busy ? busyLabel : label}</button>
      <button type="button" className="btn btn-secondary" disabled={disabled} onClick={onNo}>Keep</button>
    </div>
  </div>;
}
