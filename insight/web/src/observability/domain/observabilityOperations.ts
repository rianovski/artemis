import type { ObsEndpoint } from "../api/observability.ts";

/** Shown on an operation whose path the agent could not read (phase 15.4). */
export const UNNAMED_OPERATION_HINT = "The agent could not read the path of this request (HTTP/2 or encrypted).";

/** The name to show for an operation: the server's display name, else the raw one. */
export function operationLabel(name: string, displayName?: string | null): string {
  return displayName && displayName.trim() ? displayName : name;
}

/** True when the display name replaces a bare method with a description. */
export function isUnnamedOperation(name: string, displayName?: string | null): boolean {
  return operationLabel(name, displayName) !== name;
}

/** The chip text and tooltip for a long poll, by how it was recognised. */
export function longPollNote(row: Pick<ObsEndpoint, "long_poll" | "long_poll_reason">): { text: string; title: string } | null {
  if (!row.long_poll) return null;
  return row.long_poll_reason === "shape"
    ? { text: "long poll", title: "Its durations sit at a long, fixed wait; left out of latency" }
    : { text: "long poll", title: "Waits for work by design; left out of latency" };
}
