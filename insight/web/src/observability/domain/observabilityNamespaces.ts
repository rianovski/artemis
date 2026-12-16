// Which namespaces a cluster's agents send data from (Manage Observability ›
// Clusters). The administrator's choice travels to the cluster's controller
// with a revision; the controller reports the revision its agents run and the
// namespaces they see.
import type { ObsAgentCluster, ObsNamespaceMode, ObsNamespacePolicy, ObsReportedNamespace } from "../api/observability.ts";

export const DEFAULT_POLICY: ObsNamespacePolicy = { mode: "all", namespaces: [], revision: 0 };

export const MODE_LABELS: Record<ObsNamespaceMode, string> = {
  all: "All namespaces",
  include: "Only the chosen namespaces",
  exclude: "All but the chosen namespaces",
};

const NAME = /^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$/;

/** A name Kubernetes accepts for a namespace. */
export function validNamespace(name: string): boolean {
  return NAME.test(name);
}

export function policyOf(c: ObsAgentCluster): ObsNamespacePolicy {
  return c.namespace_policy ?? DEFAULT_POLICY;
}

/** One line for the table: what the cluster sends. */
export function policySummary(policy: ObsNamespacePolicy): string {
  const n = policy.namespaces.length;
  const ns = `${n} namespace${n === 1 ? "" : "s"}`;
  if (policy.mode === "include") return `Only ${ns}`;
  if (policy.mode === "exclude") return `All but ${ns}`;
  return "All namespaces";
}

export type ApplyState = "default" | "applied" | "waiting" | "unsupported";

/**
 * Whether the cluster runs the saved choice. A controller that never reported a
 * revision predates namespace selection: the choice is kept but not applied
 * until its agent is updated.
 */
export function applyState(c: ObsAgentCluster): ApplyState {
  const policy = policyOf(c);
  const applied = c.applied_namespace_revision ?? null;
  if (applied === null) return policy.revision === 0 ? "default" : "unsupported";
  return applied >= policy.revision ? "applied" : "waiting";
}

export interface NamespaceRow {
  name: string;
  pods: number | null;
  system: boolean;
  /** Chosen in the policy but not seen by the agents any more (or yet). */
  unseen: boolean;
}

/** Every namespace the agents see plus every chosen one, system ones last. */
export function namespaceRows(seen: ObsReportedNamespace[], chosen: string[]): NamespaceRow[] {
  const rows = new Map<string, NamespaceRow>();
  for (const ns of seen) rows.set(ns.name, { name: ns.name, pods: ns.pods, system: !!ns.system, unseen: false });
  for (const name of chosen) if (!rows.has(name)) rows.set(name, { name, pods: null, system: false, unseen: true });
  return [...rows.values()].sort((a, b) => Number(a.system) - Number(b.system) || a.name.localeCompare(b.name));
}

/** Seen namespaces the policy leaves out without anyone having chosen to: new ones under "include". */
export function unmonitored(policy: ObsNamespacePolicy, seen: ObsReportedNamespace[]): string[] {
  if (policy.mode !== "include") return [];
  const chosen = new Set(policy.namespaces);
  return seen.filter((ns) => !ns.system && !chosen.has(ns.name)).map((ns) => ns.name);
}

/** Whether a namespace's data is sent under a policy (system namespaces never are). */
export function isSent(policy: Pick<ObsNamespacePolicy, "mode" | "namespaces">, name: string, system: boolean): boolean {
  if (system) return false;
  const chosen = policy.namespaces.includes(name);
  return policy.mode === "all" || (policy.mode === "include" ? chosen : !chosen);
}

/** What saving would change, or null when it is not saveable. */
export function draftProblem(mode: ObsNamespaceMode, chosen: string[]): string | null {
  if (mode === "include" && chosen.length === 0) return "Choose at least one namespace, or pause the cluster to send nothing.";
  if (chosen.length > 500) return "At most 500 namespaces can be chosen; use the other mode instead.";
  return null;
}

/** The policy that sends exactly `sent` of `names` (system ones left out),
 * and namespaces created later too when `sendNew`. */
export function policyFor(names: readonly string[], sent: ReadonlySet<string>, sendNew: boolean): Pick<ObsNamespacePolicy, "mode" | "namespaces"> {
  if (!sendNew) return { mode: "include", namespaces: names.filter((n) => sent.has(n)).sort() };
  const left = names.filter((n) => !sent.has(n)).sort();
  return left.length ? { mode: "exclude", namespaces: left } : { mode: "all", namespaces: [] };
}

/** Whether two policies send the same namespaces. */
export function samePolicy(a: Pick<ObsNamespacePolicy, "mode" | "namespaces">, b: Pick<ObsNamespacePolicy, "mode" | "namespaces">): boolean {
  return a.mode === b.mode && [...a.namespaces].sort().join(",") === [...b.namespaces].sort().join(",");
}
