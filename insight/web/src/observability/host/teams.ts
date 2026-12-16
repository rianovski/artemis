import api from "../../utils/api";
import type { ObsTeam } from "./teamShape.ts";

export { asTeamDtos, moduleRole, type ObsTeam } from "./teamShape.ts";

/** Artemis Insight's teams, in the shape the module's views take. */
export async function fetchTeams(): Promise<ObsTeam[]> {
  const response = await api.get("/teams");
  const rows = Array.isArray(response.data) ? response.data : [];
  return rows.map((row: { id: number | string; name?: string }) => ({ id: String(row.id), name: String(row.name ?? row.id) }));
}
