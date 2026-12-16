import { useMemo, useState } from "react";
import { observabilityApi, type ObsRegistry } from "../api/observability.ts";
import type { ObsTeam } from "./teams.ts";

/**
 * Which team sees which workspace. Deny by default: a team sees a workspace
 * only once it is ticked here, beside the workspaces. Administrators only.
 */
export function TeamAccess({ registry, onChange, teams, onError }: { registry: ObsRegistry; onChange: (next: ObsRegistry) => void;
  teams: ReadonlyArray<ObsTeam>; onError: (message: string) => void }) {
  const [busy, setBusy] = useState("");
  const granted = useMemo(() => new Set(registry.workspaces.flatMap((w) => w.teams.map((t) => `${w.id}|${t.team_id}`))), [registry]);
  const toggle = async (workspaceId: number, teamId: string, allowed: boolean) => {
    const key = `${workspaceId}|${teamId}`;
    setBusy(key);
    try { onChange(await observabilityApi.setWorkspaceTeam(workspaceId, teamId, allowed)); }
    catch (e) { onError((e as Error).message); }
    finally { setBusy(""); }
  };
  if (registry.workspaces.length === 0) return <p className="muted">No workspace yet. Create one above, then give teams access here.</p>;
  if (teams.length === 0) return <p className="muted">No team yet. Teams are made under Users &amp; Teams.</p>;
  return <div className="obs-table-wrap">
    <table className="obs-table">
      <caption className="sr-only">Teams that may open each workspace</caption>
      <thead><tr><th scope="col">Workspace</th>{teams.map((t) => <th scope="col" key={t.id}>{t.name}</th>)}</tr></thead>
      <tbody>{registry.workspaces.map((w) => <tr key={w.id}>
        <th scope="row">{w.name}</th>
        {teams.map((t) => {
          const key = `${w.id}|${t.id}`;
          const on = granted.has(key);
          return <td key={t.id}><input type="checkbox" checked={on} disabled={busy === key}
            aria-label={`${t.name} may open ${w.name}`} onChange={() => void toggle(w.id, t.id, !on)} /></td>;
        })}
      </tr>)}</tbody>
    </table>
  </div>;
}
