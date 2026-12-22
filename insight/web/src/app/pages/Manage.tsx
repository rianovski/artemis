import { useCallback, useEffect, useState } from "react";
import "../../observability/styles/observability.css";
import "../../observability/styles/agent-install.css";
import "../../observability/styles/scope.css";
import { observabilityApi, type ObsProject, type ObsRegisteredWorkspace } from "../../observability/api/observability.ts";
import { TeamAccess } from "../../observability/host/TeamAccess.tsx";
import { fetchTeams, type ObsTeam } from "../../observability/host/teams.ts";
import { ManageAgentsView } from "../../observability/views/ManageAgentsView.tsx";
import { ObservabilityWorkspacesAdmin } from "../../observability/views/ObservabilityWorkspacesAdmin.tsx";
import { LoadProgressBar } from "../../observability/components/LoadProgress.tsx";
import api from "../../utils/api";
import { withBase } from "../basePath";
import { ProjectPermissionsDialog } from "../ProjectPermissions";
import { useToast } from "../toast";

type AccessCounts = Record<string, { users: number; teams: number }>;

/**
 * Manage, administrators only: workspaces and their applications, which team
 * sees which, who else may open an application, and the agents, hub and
 * install commands.
 */
export default function Manage() {
  const toast = useToast();
  const [teams, setTeams] = useState<ObsTeam[]>([]);
  const [controlPlane, setControlPlane] = useState<boolean | null>(null);
  const [counts, setCounts] = useState<AccessCounts>({});
  const [managing, setManaging] = useState<{ project: ObsProject; workspace: ObsRegisteredWorkspace } | null>(null);
  const onError = useCallback((message: string) => { toast(message, "error"); }, [toast]);
  const loadCounts = useCallback(() => {
    api.get("/project-access").then(({ data }) => setCounts(data ?? {})).catch(() => { /* the buttons show no count */ });
  }, []);
  useEffect(() => {
    let alive = true;
    fetchTeams().then((t) => { if (alive) setTeams(t); }).catch((e: Error) => onError(e.message));
    observabilityApi.agentClusters().then((r) => { if (alive) setControlPlane(r.control_plane !== false); }, () => { if (alive) setControlPlane(false); });
    loadCounts();
    return () => { alive = false; };
  }, [onError, loadCounts]);
  if (controlPlane === null) return <div className="obs-root"><LoadProgressBar /></div>;
  const teamName = (id: string) => teams.find((t) => t.id === id)?.name ?? id;
  const workspaces = <ObservabilityWorkspacesAdmin controlPlane={controlPlane}
    accessNote="Teams are given a workspace under Team access below, and see every application in it. Manage permissions on an application opens that application to more users and teams."
    teamName={teamName}
    projectActions={(project, workspace) => {
      const c = counts[String(project.id)];
      const n = c ? c.users + c.teams : 0;
      return <button className="btn btn-secondary" type="button" onClick={() => setManaging({ project, workspace })}
        title={c ? `${c.users} user(s), ${c.teams} team(s) besides the workspace's teams` : "Only the workspace's teams and administrators"}>
        Manage permissions{n ? ` (${n})` : ""}
      </button>;
    }}
    after={(registry, onChange) => <section className="agent-install-card" aria-labelledby="obs-team-access">
      <h2 id="obs-team-access">Team access</h2>
      {teams.length === 0
        ? <p className="ai-muted">No teams yet. Create them under <a href={withBase("/users")}>Users &amp; Teams</a>.</p>
        : <TeamAccess registry={registry} onChange={onChange} teams={teams} onError={onError} />}
    </section>} />;
  return <div className="obs-root">
    <LoadProgressBar />
    <ManageAgentsView controlPlane={controlPlane} workspaces={workspaces} />
    {managing && <ProjectPermissionsDialog project={managing.project} workspaceName={managing.workspace.name}
      workspaceTeams={managing.workspace.teams.map((t) => teamName(t.team_id))}
      onClose={() => { setManaging(null); loadCounts(); }} />}
  </div>;
}
