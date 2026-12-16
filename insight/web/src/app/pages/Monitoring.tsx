import { useEffect, useMemo, useState } from "react";
import "../../observability/styles/scope.css";
import { asTeamDtos, fetchTeams, moduleRole, type ObsTeam } from "../../observability/host/teams.ts";
import { ObservabilityView } from "../../observability/views/ObservabilityView.tsx";
import { LoadProgressBar } from "../../observability/components/LoadProgress.tsx";
import { displayName, useSession } from "../session";
import { useToast } from "../toast";

/** Monitoring: every workspace the person may open. */
export default function Monitoring() {
  const { user } = useSession();
  const toast = useToast();
  const [teams, setTeams] = useState<ObsTeam[]>([]);
  useEffect(() => {
    let alive = true;
    fetchTeams().then((t) => { if (alive) setTeams(t); }).catch(() => { /* names fall back to ids */ });
    return () => { alive = false; };
  }, []);
  const role = moduleRole(user?.role);
  const sessionUser = useMemo(() => ({ name: user ? displayName(user) : "", role }), [user, role]);
  const teamDtos = useMemo(() => asTeamDtos(teams), [teams]);
  return <div className="obs-root">
    <LoadProgressBar />
    <ObservabilityView showToast={(m) => toast(m)} isAdmin={role === "admin"} teams={teamDtos} user={sessionUser} />
  </div>;
}
