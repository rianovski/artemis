// What Manage Observability shows for a cluster, from what an
// administrator asked for and what the cluster's controller last reported.
import type { ObsAgent, ObsAgentCluster } from "../api/observability.ts";
import { isHostGroup } from "./observabilityHosts.ts";

export type AgentClusterStatus = "Running" | "Updating" | "Pausing" | "Paused" | "Resuming" | "Removing" | "Removed" | "Not reporting" | "No controller";

// A controller that has not asked for this many polls is gone or cut off.
const SILENT_POLLS = 5;

export function agentClusterStatus(c: ObsAgentCluster, pollSeconds: number, now = Date.now()): AgentClusterStatus {
  const seen = c.last_seen_at ? new Date(c.last_seen_at).getTime() : null;
  const silent = seen === null || now - seen > SILENT_POLLS * pollSeconds * 1000;
  if (c.desired_state === "removed") return seen !== null && !silent ? "Removing" : "Removed";
  if (seen === null) return "No controller";
  if (silent) return "Not reporting";
  if (c.desired_state === "paused") return c.reported_state === "paused" ? "Paused" : "Pausing";
  if (c.reported_state === "paused") return "Resuming";
  return c.reported_state === "updating" ? "Updating" : "Running";
}

/** A cluster whose agents report to the hub but that Artemis Insight never
 * enrolled (installed by hand): listed so every live cluster shows. Host
 * groups (VMs, Windows) count as enrolled but are left out: they are on the
 * Hosts tab. */
export type ListedAgentCluster = ObsAgentCluster & { discovered?: boolean };

export function withReportingClusters(clusters: ObsAgentCluster[], agents: ObsAgent[]): ListedAgentCluster[] {
  const known = new Set(clusters.map((c) => c.cluster));
  const found = new Map<string, ObsAgent[]>();
  for (const a of agents) {
    if (known.has(a.cluster) || a.status === "silent") continue;
    found.set(a.cluster, [...(found.get(a.cluster) ?? []), a]);
  }
  const extra = [...found].map(([cluster, list]): ListedAgentCluster => {
    const seen = list.map((a) => a.last_seen).filter((t): t is string => !!t).sort();
    return {
      cluster, desired_state: "run", auto_update: false, update_to: "", changed_by: "", changed_at: null, reported_state: "",
      version: list.find((a) => a.version)?.version ?? "", workloads: [], message: "", last_seen_at: seen[seen.length - 1] ?? null, discovered: true,
    };
  });
  return [...clusters.filter((c) => !isHostGroup(c)), ...extra].sort((a, b) => a.cluster.localeCompare(b.cluster));
}
