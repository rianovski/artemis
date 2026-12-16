/** A team as the module's views take it: only id and name are read. */
export interface TeamMemberDto {
  id: string | number;
  name: string;
}

export interface TeamDto {
  id: string;
  name: string;
  color: string;
  members: ReadonlyArray<TeamMemberDto>;
}
