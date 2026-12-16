import { useCallback, useEffect, useMemo, useState } from "react";
import type { ObsProject } from "../observability/api/observability.ts";
import api, { errorMessage } from "../utils/api";
import { Dialog } from "./Dialog";
import { displayName, type User } from "./session";

interface Grant { principal_type: "user" | "team"; id: number; name: string; granted_by: string; granted_at: string }
interface Access { users: Grant[]; teams: Grant[] }
interface Team { id: number; name: string; members: number[] }

/**
 * Who else may open one application, besides its workspace's teams and the
 * administrators. Every grant is View.
 */
export function ProjectPermissionsDialog({ project, workspaceName, workspaceTeams, onClose }: {
  project: ObsProject; workspaceName: string; workspaceTeams: string[]; onClose: () => void;
}) {
  const [access, setAccess] = useState<Access | null>(null);
  const [users, setUsers] = useState<User[]>([]);
  const [teams, setTeams] = useState<Team[]>([]);
  const [pick, setPick] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const load = useCallback(() => {
    api.get(`/project-access/${project.id}`).then(({ data }) => setAccess(data)).catch((e) => setError(errorMessage(e, "Permissions cannot be read")));
  }, [project.id]);
  useEffect(() => {
    load();
    api.get("/admin/users").then(({ data }) => setUsers(data)).catch(() => {});
    api.get("/teams").then(({ data }) => setTeams(data)).catch(() => {});
  }, [load]);

  const options = useMemo(() => {
    const granted = new Set([...(access?.users ?? []).map((g) => `user:${g.id}`), ...(access?.teams ?? []).map((g) => `team:${g.id}`)]);
    return [
      ...teams.filter((t) => !granted.has(`team:${t.id}`)).map((t) => ({ value: `team:${t.id}`, label: `Team · ${t.name}` })),
      ...users.filter((u) => u.role !== "admin" && !granted.has(`user:${u.id}`)).map((u) => ({ value: `user:${u.id}`, label: `User · ${displayName(u)} (${u.username})` })),
    ];
  }, [access, users, teams]);

  const grant = async () => {
    const [type, id] = pick.split(":");
    if (!type || !id) return;
    setBusy(true);
    setError("");
    try {
      await api.post(`/project-access/${project.id}`, { principal_type: type, principal_id: Number(id) });
      setPick("");
      load();
    } catch (e) {
      setError(errorMessage(e, "Could not add"));
    } finally {
      setBusy(false);
    }
  };
  const revoke = async (g: Grant) => {
    setBusy(true);
    try {
      await api.delete(`/project-access/${project.id}/${g.principal_type}/${g.id}`);
      load();
    } catch (e) {
      setError(errorMessage(e, "Could not remove"));
    } finally {
      setBusy(false);
    }
  };

  const rows = [...(access?.teams ?? []), ...(access?.users ?? [])];
  return <Dialog title={`Permissions · ${project.name}`} onClose={onClose} wide
    footer={<button className="ai-btn ai-btn-secondary" type="button" onClick={onClose}>Done</button>}>
    <p className="ai-muted">
      {workspaceName} opens to {workspaceTeams.length ? workspaceTeams.join(", ") : "no team yet"} and to administrators.
      Add people or teams below to let them view <b>{project.name}</b> too.
    </p>
    {error && <p className="ai-alert" role="alert">{error}</p>}
    <div className="ai-inline-form">
      <select value={pick} onChange={(e) => setPick(e.target.value)} aria-label="User or team">
        <option value="">Choose a user or team…</option>
        {options.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}
      </select>
      <button className="ai-btn ai-btn-primary" type="button" disabled={!pick || busy} onClick={grant}>Add viewer</button>
    </div>
    {access === null ? <p className="ai-muted">Loading…</p> : rows.length === 0
      ? <p className="ai-empty">Nobody besides the workspace's teams.</p>
      : <table className="ai-table">
        <thead><tr><th>Who</th><th>Type</th><th>Added by</th><th aria-label="Actions" /></tr></thead>
        <tbody>{rows.map((g) => <tr key={`${g.principal_type}:${g.id}`}>
          <td>{g.name}</td>
          <td><span className="ai-chip">{g.principal_type}</span></td>
          <td className="ai-muted">{g.granted_by || "—"}</td>
          <td className="ai-right"><button className="ai-btn ai-btn-ghost ai-btn-danger" type="button" disabled={busy} onClick={() => revoke(g)}>Remove</button></td>
        </tr>)}</tbody>
      </table>}
  </Dialog>;
}
