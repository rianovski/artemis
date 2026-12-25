// Which Azure resources need a look, and why: one set of limits for the Azure
// page, a resource's panel and the managed databases.

import type { ObsAzureColumn, ObsAzureKind, ObsAzureResource } from "../api/observability.ts";

export type AzureTone = "bad" | "warn" | "ok" | "idle";
type Values = ObsAzureResource["values"];
const RANK: Record<AzureTone, number> = { bad: 0, warn: 1, ok: 2, idle: 3 };
/** Columns that count failed requests; the share of all of them is what matters. */
const FAILED_OF_REQUESTS = new Set(["http5xx", "failed"]);

/** The share of requests a failure column stands for; null when the type counts no requests or had none. */
export function failedShare(key: string, values: Values): number | null {
  const failed = values[key], requests = values.requests;
  if (!FAILED_OF_REQUESTS.has(key) || failed === null || failed === undefined || !requests || requests <= 0) return null;
  return Math.min(100, (100 * failed) / requests);
}

/** One value on its own scale. The limits are those of the Azure monitors where there is one. */
export function azureTone(c: ObsAzureColumn, values: Values): AzureTone {
  const v = values[c.key];
  if (v === null || v === undefined) return "idle";
  const over = (warn: number, bad: number): AzureTone => (v >= bad ? "bad" : v >= warn ? "warn" : "ok");
  if (c.unit === "ratio") return v < 0.5 ? "bad" : "ok";
  if (FAILED_OF_REQUESTS.has(c.key) && values.requests !== undefined) {
    const share = failedShare(c.key, values);
    return share === null ? "ok" : share >= 10 ? "bad" : share >= 5 ? "warn" : "ok";
  }
  if (c.key === "failed" || c.key === "deadlocks") return v > 0 ? "warn" : "ok";
  // Nothing left to send a request to.
  if (c.key === "unhealthy") return v <= 0 ? "ok" : values.healthy === 0 ? "bad" : "warn";
  if (c.key === "response") return over(1, 3); // seconds
  if (c.unit !== "percent") return "ok";
  if (["availability", "vip", "dip"].includes(c.key)) return v < 99 ? "bad" : v < 99.9 ? "warn" : "ok";
  return over(75, 90);
}

/** Storage that fills within 30 days is bad, within 90 a warning. */
export const fullTone = (days: number | undefined): AzureTone => (days === undefined ? "idle" : days <= 30 ? "bad" : days <= 90 ? "warn" : "ok");

export interface AzureReason { column: ObsAzureColumn | null; tone: "bad" | "warn" }

/** What is wrong with a resource, worst first; a null column is storage about to fill. */
export function azureReasons(kind: ObsAzureKind, r: ObsAzureResource): AzureReason[] {
  const out: AzureReason[] = [];
  const add = (column: ObsAzureColumn | null, tone: AzureTone) => { if (tone === "bad" || tone === "warn") out.push({ column, tone }); };
  add(null, fullTone(r.storage_days_left));
  for (const c of kind.columns) add(c, azureTone(c, r.values));
  return out.sort((a, b) => RANK[a.tone] - RANK[b.tone]);
}

/** A resource as a whole; idle when Azure has not answered for it yet. */
export function resourceTone(kind: ObsAzureKind, r: ObsAzureResource): AzureTone {
  const worst = azureReasons(kind, r)[0];
  if (worst) return worst.tone;
  return Object.values(r.values).every((v) => v === null || v === undefined) ? "idle" : "ok";
}

export interface AzureTrouble { kind: ObsAzureKind; resource: ObsAzureResource; tone: "bad" | "warn"; reasons: AzureReason[] }

/** Every resource that needs a look over all types: bad first, then the most reasons, then by name. */
export function azureTroubles(kinds: ObsAzureKind[], resources: ObsAzureResource[]): AzureTrouble[] {
  const byKey = new Map(kinds.map((k) => [k.key, k]));
  return resources.flatMap((resource) => {
    const kind = byKey.get(resource.kind), reasons = kind ? azureReasons(kind, resource) : [];
    return kind && reasons.length ? [{ kind, resource, tone: reasons[0].tone, reasons }] : [];
  }).sort((a, b) => RANK[a.tone] - RANK[b.tone] || b.reasons.length - a.reasons.length || a.resource.name.localeCompare(b.resource.name));
}

/** Worst first, otherwise as they came. */
export function worstResources(kind: ObsAzureKind, resources: ObsAzureResource[]): ObsAzureResource[] {
  return resources.map((r, i) => ({ r, i, rank: RANK[resourceTone(kind, r)] })).sort((a, b) => a.rank - b.rank || a.i - b.i).map((x) => x.r);
}
