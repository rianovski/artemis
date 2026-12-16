import type { TeamDto } from "../api/roster.ts";

/** A Artemis Insight team as the module names it: the id is the one workspace grants and sessions use. */
export interface ObsTeam { id: string; name: string }

/** The views take Artemis Insight's team shape; only id and name are read. */
export const asTeamDtos = (teams: ReadonlyArray<ObsTeam>): TeamDto[] =>
  teams.map((t) => ({ id: t.id, name: t.name, color: "", members: [] }));

/** Artemis Insight role → the module's role (the server maps it the same way). */
export function moduleRole(role: string | undefined): "admin" | "staff" | "guest" {
  if (role === "admin") return "admin";
  if (role === "operator") return "staff";
  return "guest";
}
