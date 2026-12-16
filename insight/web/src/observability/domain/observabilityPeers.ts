import type { ObsDependencyKind, ObsNodeHealth } from "../api/observability.ts";

/** How a peer of each kind reads on a page (phase 15.2). Peers are named by core-api, never by address. */
export interface PeerKindInfo { label: string; plural: string; /** Left-edge and glyph colour: a token. */ color: string }

export const PEER_KINDS: Record<ObsDependencyKind, PeerKindInfo> = {
  service: { label: "Service", plural: "services", color: "var(--blue-500)" },
  database: { label: "Database", plural: "databases", color: "var(--green-500)" },
  cache: { label: "Cache", plural: "caches", color: "var(--purple-500)" },
  queue: { label: "Queue", plural: "queues", color: "var(--orange-500)" },
  external: { label: "External", plural: "external peers", color: "var(--neutral-500)" },
  private: { label: "Private endpoint", plural: "private endpoints", color: "var(--neutral-500)" },
  kubernetes: { label: "Kubernetes", plural: "Kubernetes calls", color: "var(--cyan-500)" },
  local: { label: "Same pod", plural: "same-pod calls", color: "var(--neutral-400)" },
  telemetry: { label: "Tracer agent", plural: "tracer agent calls", color: "var(--neutral-400)" },
};

/** Section order of the Linked panel: what the service is built on first. */
export const PEER_KIND_ORDER: ObsDependencyKind[] = ["service", "database", "cache", "queue", "external", "private", "kubernetes", "local", "telemetry"];

export const peerKind = (kind: string): PeerKindInfo => PEER_KINDS[kind as ObsDependencyKind] ?? PEER_KINDS.external;

export const HEALTH_LABELS: Record<ObsNodeHealth, string> = { ok: "Healthy", warn: "Degraded", critical: "Failing", unknown: "No judgement" };
export const HEALTH_COLORS: Record<ObsNodeHealth, string> = { ok: "var(--green-500)", warn: "var(--amber-500)", critical: "var(--red-500)", unknown: "var(--neutral-400)" };

/** A box's width by traffic: square-root scale so one busy service does not shrink the rest, clamped. */
export function boxWidth(rps: number | null, busiest: number, min = 176, max = 232): number {
  if (!rps || rps <= 0 || busiest <= 0) return min;
  return Math.round(min + (max - min) * Math.min(1, Math.sqrt(rps / busiest)));
}

/** Calls to a pod's own address, to a cluster's API and to the internet are not services to open. */
export const opensService = (kind: string) => kind === "service";
