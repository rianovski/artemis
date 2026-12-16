// One place for a cluster's namespaces: whether each is sent, and which of the
// cluster's projects it goes to. Opened from Clusters (Namespaces) and from
// Workspaces (Edit on a cluster project), which then also edits that project's
// name and workspace.
import { useEffect, useState, type FormEvent } from "react";
import { Dialog } from "../components/Dialog.tsx";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsAgentCluster, ObsProject, ObsRegisteredWorkspace, ObsRegistry, ObsReportedNamespace, ObservabilityApi } from "../api/observability.ts";
import { applyState, draftProblem, isSent, policyFor, policyOf, samePolicy, validNamespace } from "../domain/observabilityNamespaces.ts";
import { namespaceAssignments, namespaceMoves, slugify } from "../domain/observabilityWorkspaces.ts";

/** "New project…" in a namespace's project list. */
const NEW_PROJECT = -1;

interface Row { name: string; pods: number | null; system: boolean; projectId: number; label?: string }

export function ClusterNamespacesDialog({ api, cluster, agentCluster, project, workspaces: given, seen: givenSeen, onSaved, onClose }: {
  api: ObservabilityApi;
  cluster: string;
  /** The cluster's controller record: what it sends. Without it (no control plane) only projects are chosen. */
  agentCluster?: ObsAgentCluster;
  /** The project being edited from Workspaces: its name and workspace are edited too. */
  project?: ObsProject;
  workspaces?: ObsRegisteredWorkspace[];
  seen?: readonly ObsReportedNamespace[];
  onSaved: (registry: ObsRegistry) => void;
  onClose: () => void;
}) {
  const [registry, setRegistry] = useState<{ workspaces: ObsRegisteredWorkspace[]; seen: readonly ObsReportedNamespace[] } | null>(
    given ? { workspaces: given, seen: givenSeen ?? agentCluster?.seen_namespaces ?? [] } : null);
  const [loadError, setLoadError] = useState("");
  useEffect(() => {
    if (registry) return;
    api.registry().then((r) => setRegistry({ workspaces: r.workspaces, seen: r.cluster_namespaces?.[cluster] ?? agentCluster?.seen_namespaces ?? [] }), (err: Error) => setLoadError(err.message));
  }, [api, cluster, agentCluster, registry]);
  const title = project ? `Edit ${project.name}` : `Namespaces of ${cluster}`;
  return <Dialog label={title} onClose={onClose}>
    <div className="modal-header">
      <h3>{title}</h3>
      <button type="button" className="modal-close-btn" aria-label="Close" onClick={onClose}><Icon name="close" /></button>
    </div>
    {registry ? <Form api={api} cluster={cluster} agentCluster={agentCluster} project={project} workspaces={registry.workspaces} seen={registry.seen} onSaved={onSaved} onClose={onClose} />
      : <div className="modal-body">{loadError ? <div className="notice error">{loadError}</div> : <Skeleton lines={4} />}</div>}
  </Dialog>;
}

function Form({ api, cluster, agentCluster, project, workspaces, seen, onSaved, onClose }: {
  api: ObservabilityApi; cluster: string; agentCluster?: ObsAgentCluster; project?: ObsProject;
  workspaces: ObsRegisteredWorkspace[]; seen: readonly ObsReportedNamespace[];
  onSaved: (registry: ObsRegistry) => void; onClose: () => void;
}) {
  const allProjects = workspaces.flatMap((w) => w.projects);
  const onCluster = allProjects.filter((p) => p.kind === "agent" && p.cluster === cluster);
  const rest = onCluster.find((p) => p.project === cluster);
  const others = onCluster.filter((p) => p.project !== cluster).sort((a, b) => a.name.localeCompare(b.name));
  const policy = agentCluster ? policyOf(agentCluster) : undefined;

  // Every namespace: those the agents see, those in a project, those in the policy; system ones last.
  const rows: Row[] = (() => {
    const out = new Map<string, Row>();
    for (const a of namespaceAssignments(cluster, allProjects, seen)) out.set(a.name, { name: a.name, pods: a.pods || null, system: false, projectId: a.projectId, label: a.label });
    for (const ns of seen) if (ns.system && !out.has(ns.name)) out.set(ns.name, { name: ns.name, pods: ns.pods, system: true, projectId: 0 });
    for (const name of policy?.namespaces ?? []) if (!out.has(name)) out.set(name, { name, pods: null, system: false, projectId: 0 });
    return [...out.values()].sort((a, b) => Number(a.system) - Number(b.system) || a.name.localeCompare(b.name));
  })();
  const names = rows.filter((r) => !r.system).map((r) => r.name);

  const [name, setName] = useState(project?.name ?? "");
  const [target, setTarget] = useState(project?.workspace_id ?? 0);
  const [chosen, setChosen] = useState<Map<string, number>>(() => new Map(rows.filter((r) => !r.system && !r.label).map((r) => [r.name, r.projectId])));
  const [sent, setSent] = useState<Set<string>>(() => new Set(policy ? names.filter((n) => isSent(policy, n, false)) : names));
  const [sendNew, setSendNew] = useState(policy ? policy.mode !== "include" : true);
  const [added, setAdded] = useState<string[]>([]);
  const [typed, setTyped] = useState("");
  const [freshName, setFreshName] = useState("");
  const [filter, setFilter] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  const allRows: Row[] = [...rows, ...added.filter((n) => !rows.some((r) => r.name === n)).map((n): Row => ({ name: n, pods: null, system: false, projectId: 0 }))]
    .sort((a, b) => Number(a.system) - Number(b.system) || a.name.localeCompare(b.name));
  const allNames = allRows.filter((r) => !r.system).map((r) => r.name);
  const shown = allRows.filter((r) => !filter.trim() || r.name.includes(filter.trim().toLowerCase()));
  const restName = rest?.name ?? `No application (${cluster})`;
  const nameOf = (id: number) => id ? others.find((p) => p.id === id)?.name ?? "" : restName;
  const projectOf = (r: Row) => r.label ? r.projectId : chosen.get(r.name) ?? 0;

  const nextPolicy = policyFor(allNames, sent, sendNew);
  const policyChanged = !!policy && !samePolicy(policy, nextPolicy);
  const policyProblem = policy && policyChanged ? draftProblem(nextPolicy.mode, nextPolicy.namespaces) : null;
  const fresh = [...chosen].filter(([, id]) => id === NEW_PROJECT).map(([ns]) => ns).sort();
  const freshId = slugify(freshName);
  const freshTaken = !!freshId && onCluster.some((p) => p.project === freshId || p.name.toLowerCase() === freshName.trim().toLowerCase());
  const { shrink, grow } = namespaceMoves(others, new Map([...chosen].map(([ns, id]) => [ns, id === NEW_PROJECT ? 0 : id])));
  const unsentInProject = policy ? allRows.filter((r) => !r.system && projectOf(r) !== 0 && !sent.has(r.name)) : [];
  const to = workspaces.find((w) => w.id === target);
  const from = project ? workspaces.find((w) => w.id === project.workspace_id) : undefined;
  const gain = project && to && from && to.id !== from.id ? to.teams.map((t) => t.team_id).filter((t) => !from.teams.some((f) => f.team_id === t)) : [];
  const lose = project && to && from && to.id !== from.id ? from.teams.map((t) => t.team_id).filter((t) => !to.teams.some((f) => f.team_id === t)) : [];
  const blocked = !!policyProblem || (fresh.length > 0 && (!freshId || freshTaken)) || (!!project && !name.trim());
  const inFocus = project ? allRows.filter((r) => projectOf(r) === (project.project === cluster ? 0 : project.id) && !r.system).length : 0;

  function pick(ns: string, id: number) {
    const next = new Map(chosen);
    next.set(ns, id);
    setChosen(next);
    // A namespace given to a project is sent: a project of unsent namespaces would show nothing.
    if (policy && id !== 0 && !sent.has(ns)) setSent(new Set([...sent, ns]));
  }
  function toggleSent(ns: string, on: boolean) {
    const next = new Set(sent);
    if (on) next.add(ns); else next.delete(ns);
    setSent(next);
  }
  function add() {
    const ns = typed.trim().toLowerCase();
    if (!validNamespace(ns)) { setError("A namespace name is lower-case letters, digits and hyphens, at most 63 characters."); return; }
    setError("");
    if (!allNames.includes(ns)) { setAdded([...added, ns]); setChosen(new Map([...chosen, [ns, 0]])); }
    setSent(new Set([...sent, ns]));
    setTyped("");
  }

  async function save(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setError("");
    try {
      let registry: ObsRegistry | null = null;
      if (project) registry = await api.updateProject(project.id, target, name.trim());
      if (policyChanged) await api.setAgentNamespaces(cluster, nextPolicy.mode, nextPolicy.namespaces);
      // Projects losing namespaces first, so none is in two projects at once.
      for (const move of shrink) registry = await api.setProjectNamespaces(move.id, move.namespaces);
      if (fresh.length) registry = await api.createProject({ workspace_id: target || rest?.workspace_id || others[0]?.workspace_id || workspaces[0]!.id, kind: "agent", name: freshName.trim(), cluster, project: freshId, namespaces: fresh });
      for (const move of grow) registry = await api.setProjectNamespaces(move.id, move.namespaces);
      onSaved(registry ?? await api.registry());
      onClose();
    } catch (err) {
      setError((err as Error).message);
      setBusy(false);
    }
  }

  const unsupported = agentCluster && (applyState(agentCluster) === "unsupported" || (agentCluster.applied_namespace_revision == null && seen.length === 0));
  return <form onSubmit={save}>
    <div className="modal-body obs-registry-form">
      {error && <div className="notice error">{error}</div>}
      {project && <>
        <label>Name<input value={name} onChange={(event) => setName(event.target.value)} maxLength={120} required /></label>
        <label>Workspace<select value={target} onChange={(event) => setTarget(Number(event.target.value))}>
          {workspaces.map((w) => <option key={w.id} value={w.id}>{w.name}</option>)}
        </select></label>
      </>}
      <fieldset className="obs-registry-kinds">
        <legend>Namespaces of {cluster}</legend>
        <p className="muted">
          {policy ? "Send: whether the agents collect it at all. " : ""}Application: where its data shows. Each namespace goes to one application{rest ? <>; what no other application takes stays in {rest.name}</> : null}. Pick New application… to split some off.
        </p>
        {unsupported && <div className="notice">This cluster's agent does not apply a namespace choice yet. It takes effect once the agent is updated.</div>}
        <div className="agent-ns-tools">
          {allRows.length > 8 && <input type="search" aria-label="Filter namespaces" placeholder="Filter namespaces" value={filter} onChange={(event) => setFilter(event.target.value)} />}
          <span className="muted">{policy ? `${allNames.filter((n) => sent.has(n)).length} of ${allNames.length} sent` : `${allNames.length} namespaces`}{project ? ` · ${inFocus} in ${project.name}` : ""}</span>
        </div>
        {shown.length ? <ul className={`agent-ns-list obs-ns-assign${policy ? " has-send" : ""}`} aria-label={`Namespaces of ${cluster}`}>
          {shown.map((r) => <li key={r.name} className={r.system ? "is-system" : undefined}>
            {policy && <input type="checkbox" aria-label={`Send ${r.name}`} checked={!r.system && sent.has(r.name)} disabled={busy || r.system} onChange={(event) => toggleSent(r.name, event.target.checked)} />}
            <span className="agent-ns-name">{r.name}</span>
            <small className="muted">{r.system ? "system, never sent" : r.pods ? `${r.pods} pod${r.pods === 1 ? "" : "s"}` : "not seen yet"}</small>
            {r.system ? <span />
              : r.label ? <small className="muted">{nameOf(r.projectId) || r.label}, by its label</small>
              : <select aria-label={`Application of ${r.name}`} value={chosen.get(r.name) ?? 0} disabled={busy} onChange={(event) => pick(r.name, Number(event.target.value))}>
                <option value={0}>{restName}</option>
                {others.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
                <option value={NEW_PROJECT}>New application…</option>
              </select>}
          </li>)}
        </ul> : <p className="muted">{allRows.length ? "No namespace matches." : `The agents on ${cluster} have not reported their namespaces yet. Add names below.`}</p>}
        <div className="agent-ns-add">
          <input aria-label="Add a namespace by name" placeholder="Namespace not in the list yet, e.g. one about to be created" value={typed} onChange={(event) => setTyped(event.target.value)}
            onKeyDown={(event) => { if (event.key === "Enter") { event.preventDefault(); add(); } }} maxLength={63} disabled={busy} />
          <button className="btn btn-secondary" type="button" disabled={busy || !typed.trim()} onClick={add}>Add</button>
        </div>
        {policy && <label className="obs-registry-check"><input type="checkbox" checked={sendNew} disabled={busy} onChange={(event) => setSendNew(event.target.checked)} />
          <span>Also send new namespaces automatically<small>{sendNew ? "A namespace created in the cluster later is sent right away; untick one above to leave it out." : "A namespace created in the cluster later stays unsent until you tick it above."}</small></span></label>}
        {fresh.length > 0 && <label>New application's name<input value={freshName} onChange={(event) => setFreshName(event.target.value)} maxLength={120} required placeholder="DemoShop SIT" aria-invalid={freshTaken} />
          <small>{freshTaken ? `${cluster} already has an application of that name.` : `Takes ${fresh.join(", ")}${freshId ? `; its data shows as ${cluster}/${freshId}` : ""}.`}</small></label>}
        {unsentInProject.length > 0 && <div className="notice obs-ns-unsent" role="status">
          <span>Not sent, so their application shows nothing from them: {unsentInProject.map((r) => r.name).join(", ")}.</span>
          <button type="button" className="btn btn-secondary obs-btn-sm" disabled={busy} onClick={() => setSent(new Set([...sent, ...unsentInProject.map((r) => r.name)]))}>Send them</button>
        </div>}
        {policyProblem && <div className="notice error">{policyProblem}</div>}
        <small className="muted">Saved changes reach the cluster within a minute or two. They apply to new data only; data already sent keeps its application.</small>
      </fieldset>
      {(gain.length > 0 || lose.length > 0) && <div className="notice" role="status">
        Moving changes who can open it.{gain.length > 0 && <> Gains access: {gain.join(", ")}.</>}{lose.length > 0 && <> Loses access: {lose.join(", ")}.</>}
      </div>}
    </div>
    <div className="modal-footer">
      <button className="btn btn-secondary" type="button" disabled={busy} onClick={onClose}>Cancel</button>
      <button className="btn btn-primary" type="submit" disabled={busy || blocked}>{busy ? "Saving…" : "Save"}</button>
    </div>
  </form>;
}
