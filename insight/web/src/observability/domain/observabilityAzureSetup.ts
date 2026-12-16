// Setup › Azure: filtering the catalog an administrator checks from, and
// whether a checked resource sends data yet.
import type { ObsAzure, ObsAzureCatalogItem } from "../api/observability.ts";
import type { SetupStatus } from "./observabilitySetupCatalog.ts";

export interface AzureFilter { kind: string; subscription: string; q: string; only: boolean }

/** At most this many rows are drawn; the filters narrow the rest. */
export const AZURE_ROWS_SHOWN = 300;

/**
 * The catalog rows a filter keeps: saved ones first, then by type and name.
 * Order follows what is saved, not each click, so a row stays under the pointer.
 */
export function azureCatalogRows(resources: readonly ObsAzureCatalogItem[], filter: AzureFilter, checked: ReadonlySet<string>, saved: ReadonlySet<string> = checked): ObsAzureCatalogItem[] {
  const words = filter.q.trim().toLowerCase().split(/\s+/).filter(Boolean);
  return resources
    .filter((r) => (!filter.kind || r.kind === filter.kind)
      && (!filter.subscription || r.subscription === filter.subscription)
      && (!filter.only || checked.has(r.id))
      && words.every((w) => `${r.name} ${r.resource_group}`.toLowerCase().includes(w)))
    .sort((a, b) => Number(saved.has(b.id)) - Number(saved.has(a.id)) || a.kind.localeCompare(b.kind) || a.name.localeCompare(b.name));
}

/** "reporting" once the workspace's Azure page has a value for it; null while unread. */
export function azureDataState(live: ObsAzure | null, id: string): "reporting" | "waiting" | null {
  if (!live) return null;
  const r = live.resources.find((x) => x.id === id);
  return r && Object.values(r.values).some((v) => v !== null && v !== undefined) ? "reporting" : "waiting";
}

/** The Setup card: how many resources the workspace monitors (null: unread or not connected). */
export function azureStatus(count: number | null): SetupStatus {
  if (count === null) return { tone: "info", text: "App Service · VMs · databases" };
  if (!count) return { tone: "none", text: "Not set up" };
  return { tone: "ok", text: `${count.toLocaleString("en-GB")} resource${count === 1 ? "" : "s"} monitored` };
}

/** Checks are for the whole workspace: project_id 0 in the API. */
export const AZURE_WHOLE_WORKSPACE = 0;
