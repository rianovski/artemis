// Manage Observability › Setup › Azure (2026-12-16): an administrator checks
// the Azure resources a workspace monitors (App Services, VMs, AKS, databases
// and the rest); Artemis Insight reads only those, every minute, with Azure Monitor's
// batch API, and the Azure page of each of the workspace's applications lists
// them. (Per application for a few hours that day; the user asked for the
// workspace back. Checks are stored with project_id 0, the whole workspace.)
import { useEffect, useMemo, useState } from "react";
import { withBase } from "../../app/basePath.ts";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsAzure, ObsAzureCatalog, ObsAzureCatalogItem, ObsProject, ObsRegisteredWorkspace, ObservabilityApi } from "../api/observability.ts";
import { workspaceKey } from "../domain/observabilityWorkspaces.ts";
import { azureCatalogRows, azureDataState, AZURE_ROWS_SHOWN, AZURE_WHOLE_WORKSPACE, type AzureFilter } from "../domain/observabilityAzureSetup.ts";

const number = (n: number) => n.toLocaleString("en-GB");

export function AzureFlow({ api, workspace, onSaved, onDirty }: {
  api: ObservabilityApi; workspace: ObsRegisteredWorkspace;
  /** After a save: how many resources the workspace now monitors. */
  onSaved: (count: number) => void;
  /** Whether there are checks not saved yet (closing the panel asks first). */
  onDirty: (dirty: boolean) => void;
}) {
  const [catalog, setCatalog] = useState<ObsAzureCatalog | null>(null);
  const [catalogError, setCatalogError] = useState("");
  const [saved, setSaved] = useState<Set<string> | null>(null);
  const [checked, setChecked] = useState<Set<string>>(new Set());
  const [filter, setFilter] = useState<AzureFilter>({ kind: "", subscription: "", q: "", only: false });
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<{ tone: "ok" | "error"; text: string } | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  // The first project of the workspace: the Azure page is read through it.
  // The Azure page to open: the workspace's Azure application if it has one.
  // Made by the first save with something checked (kind azure: its menu is the Azure page only).
  const [made, setMade] = useState<ObsProject | null>(null);
  const azureApp = made ?? workspace.projects.find((p) => p.kind === "azure");
  const pair = azureApp ?? workspace.projects[0];
  const azureHref = pair ? withBase(`/observability?${new URLSearchParams({ menu: "observability", ws: workspaceKey(pair), view: "azure" }).toString()}`) : "";
  const [live, setLive] = useState<ObsAzure | null>(null);

  const loadCatalog = (refresh = false) => {
    setRefreshing(refresh);
    return api.azureCatalog(refresh).then((c) => { setCatalog(c); setCatalogError(""); }, (e: Error) => setCatalogError(e.message)).finally(() => setRefreshing(false));
  };
  useEffect(() => { void loadCatalog(); }, [api]);
  useEffect(() => {
    api.azureSelection(workspace.id, AZURE_WHOLE_WORKSPACE).then((s) => {
      const ids = new Set(s.resources.map((r) => r.id));
      setSaved(ids);
      setChecked(new Set(ids));
    }, (e: Error) => setNotice({ tone: "error", text: e.message }));
  }, [api, workspace.id]);
  const readLive = () => { if (pair) api.azure(pair.cluster, pair.project).then(setLive, () => setLive(null)); };
  useEffect(() => {
    readLive();
    const timer = window.setInterval(readLive, 30_000);
    return () => window.clearInterval(timer);
  }, [api, pair?.cluster, pair?.project]);

  const added = saved ? [...checked].filter((id) => !saved.has(id)).length : 0;
  const removed = saved ? [...saved].filter((id) => !checked.has(id)).length : 0;
  const dirty = added + removed > 0;
  useEffect(() => { onDirty(dirty); }, [dirty]);
  useEffect(() => () => onDirty(false), []);

  const kindLabel = useMemo(() => new Map((catalog?.kinds ?? []).map((k) => [k.key, k.label])), [catalog]);
  const subscriptions = useMemo(() => [...new Set((catalog?.resources ?? []).map((r) => r.subscription).filter(Boolean))].sort(), [catalog]);
  const countByKind = useMemo(() => {
    const out = new Map<string, number>();
    for (const r of catalog?.resources ?? []) out.set(r.kind, (out.get(r.kind) ?? 0) + 1);
    return out;
  }, [catalog]);
  const rows = useMemo(() => catalog ? azureCatalogRows(catalog.resources, filter, checked, saved ?? new Set()) : [], [catalog, filter, checked, saved]);
  const shown = rows.slice(0, AZURE_ROWS_SHOWN);
  const allShownChecked = shown.length > 0 && shown.every((r) => checked.has(r.id));

  function toggle(id: string) {
    setChecked((prev) => { const next = new Set(prev); if (next.has(id)) next.delete(id); else next.add(id); return next; });
  }
  function toggleShown() {
    setChecked((prev) => {
      const next = new Set(prev);
      for (const r of shown) { if (allShownChecked) next.delete(r.id); else next.add(r.id); }
      return next;
    });
  }
  async function save() {
    if (saving) return;
    setSaving(true);
    setNotice(null);
    try {
      const result = await api.setAzureSelection(workspace.id, AZURE_WHOLE_WORKSPACE, [...checked]);
      const ids = new Set(result.resources.map((r) => r.id));
      setSaved(ids);
      setChecked(new Set(ids));
      if (result.application) setMade(result.application);
      onSaved(ids.size);
      const where = result.application ? ` They show in ${result.application.name} within two or three minutes.` : " New ones show on the Azure page within two or three minutes.";
      setNotice({ tone: "ok", text: `Saved: ${workspace.name} monitors ${number(ids.size)} Azure resource${ids.size === 1 ? "" : "s"}.${where}` });
      readLive();
    } catch (e) {
      setNotice({ tone: "error", text: `Not saved: ${(e as Error).message}` });
    } finally {
      setSaving(false);
    }
  }

  const checkedItems: ObsAzureCatalogItem[] = useMemo(() => {
    const byId = new Map((catalog?.resources ?? []).map((r) => [r.id, r]));
    return [...(saved ?? [])].map((id) => byId.get(id)).filter((r): r is ObsAzureCatalogItem => Boolean(r)).sort((a, b) => a.kind.localeCompare(b.kind) || a.name.localeCompare(b.name));
  }, [catalog, saved]);

  return <>
    <section className="obs-setup-step">
      <h4><span className="obs-instrument-num" aria-hidden="true">1</span>Choose what {workspace.name} monitors</h4>
      <p className="muted">Every Azure resource the read-only service principal sees. Checked resources are read every minute with Azure Monitor's batch API (50 a call), so checking many does not run into Azure's limits. Their metrics arrive about two minutes late.</p>
      {catalogError ? <div className="notice error" role="alert">{catalogError} <button type="button" className="btn btn-secondary obs-btn-sm" onClick={() => void loadCatalog(true)}>Try again</button></div>
        : !catalog || !saved ? <Skeleton lines={6} /> : <>
        <div className="obs-filter-bar obs-azure-pick-filters">
          <label><span>Type</span>
            <select aria-label="Resource type" value={filter.kind} onChange={(e) => setFilter({ ...filter, kind: e.target.value })}>
              <option value="">All types ({number(catalog.resources.length)})</option>
              {catalog.kinds.filter((k) => countByKind.get(k.key)).map((k) => <option key={k.key} value={k.key}>{k.label} ({number(countByKind.get(k.key) ?? 0)})</option>)}
            </select>
          </label>
          <label><span>Subscription</span>
            <select aria-label="Subscription" value={filter.subscription} onChange={(e) => setFilter({ ...filter, subscription: e.target.value })}>
              <option value="">All subscriptions</option>
              {subscriptions.map((s) => <option key={s} value={s}>{s}</option>)}
            </select>
          </label>
          <input type="search" className="obs-filter" aria-label="Search Azure resources" placeholder="Name or resource group" value={filter.q} onChange={(e) => setFilter({ ...filter, q: e.target.value })} />
          <label className="obs-setup-pick"><input type="checkbox" checked={filter.only} onChange={(e) => setFilter({ ...filter, only: e.target.checked })} />Checked only</label>
          <button type="button" className="btn btn-secondary obs-btn-sm" onClick={() => void loadCatalog(true)} disabled={refreshing} title="Ask Azure again for new resources">{refreshing ? "Reloading…" : "Reload list"}</button>
        </div>
        {!rows.length ? <p className="muted">No resource matches.</p> : <div className="table-wrap obs-azure-pick">
          <table>
            <thead><tr>
              <th className="obs-azure-pick-check"><input type="checkbox" aria-label={allShownChecked ? "Uncheck every resource shown" : "Check every resource shown"} checked={allShownChecked} onChange={toggleShown} /></th>
              <th>Resource</th><th>Type</th><th>Subscription</th><th>Region</th>
            </tr></thead>
            <tbody>{shown.map((r) => <tr key={r.id} className={checked.has(r.id) ? "is-selected" : undefined}>
              <td className="obs-azure-pick-check"><input type="checkbox" aria-label={`Monitor ${r.name}`} checked={checked.has(r.id)} onChange={() => toggle(r.id)} /></td>
              <td><label className="obs-azure-pick-name" onClick={(e) => { e.preventDefault(); toggle(r.id); }}>{r.name}</label>
                <small className="muted obs-block">{r.resource_group}{r.state && r.state !== "Running" && r.state !== "Succeeded" && r.state !== "VM running" ? ` · ${r.state}` : ""}</small></td>
              <td>{kindLabel.get(r.kind) ?? r.kind}</td>
              <td>{r.subscription || "-"}</td>
              <td>{r.location}</td>
            </tr>)}</tbody>
          </table>
        </div>}
        {rows.length > shown.length && <p className="muted">Showing {number(shown.length)} of {number(rows.length)}: narrow it with the type, subscription or search. The header box checks only those shown.</p>}
        <div className="obs-azure-pick-bar" role="status">
          <span><strong>{number(checked.size)}</strong> checked{dirty ? <span className="muted"> · {added ? `${number(added)} to add` : ""}{added && removed ? ", " : ""}{removed ? `${number(removed)} to remove` : ""}, not saved</span> : null}</span>
          <span className="button-row">
            {dirty && <button type="button" className="btn btn-secondary" onClick={() => setChecked(new Set(saved))} disabled={saving}>Undo</button>}
            <button type="button" className="btn btn-primary" onClick={() => void save()} disabled={!dirty || saving} aria-busy={saving}>{saving ? "Saving…" : "Save"}</button>
          </span>
        </div>
      </>}
      {notice && <div className={`notice${notice.tone === "error" ? " error" : ""}`} role={notice.tone === "error" ? "alert" : "status"}>{notice.text}</div>}
    </section>
    <section className="obs-setup-step">
      <h4><span className="obs-instrument-num" aria-hidden="true">2</span>Check</h4>
      {!saved ? <Skeleton lines={3} /> : !checkedItems.length ? <p className="muted">Nothing is monitored yet: check resources above and save.</p> : <>
        <ul className="obs-azure-check-list">{checkedItems.slice(0, 50).map((r) => {
          const state = azureDataState(live, r.id);
          return <li key={r.id}>
            <span>{r.name}<small className="muted"> · {kindLabel.get(r.kind) ?? r.kind}</small></span>
            <span className={`agent-install-state ${state === "reporting" ? "is-installed" : "is-waiting"}`}>{state === "reporting" ? "Reporting" : state === "waiting" ? <><span className="obs-spinner" aria-hidden="true" />Waiting for first data</> : "Checking"}</span>
          </li>;
        })}</ul>
        {checkedItems.length > 50 && <p className="muted">and {number(checkedItems.length - 50)} more.</p>}
        {pair && <a className="btn btn-primary" href={azureHref}><Icon name="topology" />Open {azureApp ? azureApp.name : `Azure for ${workspace.name}`}</a>}
      </>}
    </section>
  </>;
}
