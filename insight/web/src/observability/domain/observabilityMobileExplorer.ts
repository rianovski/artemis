import type { ObsMobileExplorerMeasure, ObsMobileExplorerQuery, ObsMobileExplorerType, ObsMobileExplorerViz } from "../api/observability.ts";

// Mobile phase M3: the Mobile RUM Explorer's choices, kept pure so they are
// tested. core-api checks every name again (artemis/mobile_explorer.go).

export const EXPLORER_TYPES: ReadonlyArray<readonly [ObsMobileExplorerType, string]> = [
  ["sessions", "Sessions"], ["views", "Views"], ["actions", "Actions"], ["errors", "Errors"],
  ["resources", "Resources"], ["long_tasks", "Long tasks"], ["vitals", "Vitals"], ["journeys", "Journeys"],
];

/** The types with a duration: they can show a p75/p95 and a distribution. */
const TIMED = new Set<ObsMobileExplorerType>(["views", "resources", "long_tasks", "journeys"]);

export const EXPLORER_VIZS: ReadonlyArray<readonly [ObsMobileExplorerViz, string]> = [
  ["list", "List"], ["timeseries", "Timeseries"], ["toplist", "Top list"], ["table", "Table"],
  ["distribution", "Distribution"], ["geomap", "Countries"], ["funnel", "Funnel"],
];

const MEASURE_LABELS: Record<ObsMobileExplorerMeasure, string> = { count: "Events", sessions: "Sessions", users: "People", p75: "p75 duration", p95: "p95 duration" };

/** The visualisations an event type can be shown as. */
export function vizsFor(type: ObsMobileExplorerType): ObsMobileExplorerViz[] {
  return EXPLORER_VIZS.map(([v]) => v).filter((v) => v !== "distribution" || TIMED.has(type));
}

/** The measures a type can count, labelled ("Events" is "Sessions" for sessions). */
export function measuresFor(type: ObsMobileExplorerType): Array<[ObsMobileExplorerMeasure, string]> {
  const all: ObsMobileExplorerMeasure[] = type === "sessions" ? ["sessions", "users"] : ["count", "sessions", "users"];
  if (TIMED.has(type)) all.push("p75", "p95");
  return all.map((m) => [m, MEASURE_LABELS[m]]);
}

/** Group-by keys the explorer offers for a type, beside the app's own attributes. */
export function groupsFor(type: ObsMobileExplorerType): Array<[string, string]> {
  const common: Array<[string, string]> = [["version", "Version"], ["os", "OS"], ["country", "Country"], ["device", "Device"], ["device.type", "Device type"], ["network", "Network"], ["screen", "Screen"]];
  const own: Partial<Record<ObsMobileExplorerType, Array<[string, string]>>> = {
    errors: [["kind", "Kind"], ["exception", "Exception"]],
    resources: [["route", "Route"], ["method", "Method"], ["status", "Status"], ["operation", "GraphQL operation"], ["graphql", "GraphQL outcome"], ["error_type", "Error type"]],
    actions: [["action", "Element"], ["action.type", "Action"], ["frustration", "Frustration"]],
    long_tasks: [["kind", "Kind"]],
    vitals: [["thermal", "Heat"]],
    journeys: [["journey", "Journey"], ["step", "Step"]],
  };
  return [...(own[type] ?? []), ...common];
}

/**
 * The request the page sends, fixed so it is always valid: a visualisation
 * the type cannot have falls back to the list, a measure it cannot count to
 * its first one, Countries groups by country, and the list ignores grouping.
 */
export function explorerQuery(q: ObsMobileExplorerQuery): Required<Pick<ObsMobileExplorerQuery, "type" | "viz" | "measure">> & ObsMobileExplorerQuery {
  const type = q.type ?? "sessions";
  const viz = q.viz && vizsFor(type).includes(q.viz) ? q.viz : "list";
  const measures = measuresFor(type).map(([m]) => m);
  const measure = q.measure && measures.includes(q.measure) ? q.measure : measures[0];
  const grouped = viz === "timeseries" || viz === "toplist" || viz === "table";
  const out: ReturnType<typeof explorerQuery> = { type, viz, measure };
  if (viz === "geomap") out.group = "country";
  else if (grouped && q.group) out.group = q.group;
  if (viz === "funnel" && q.steps?.length) out.steps = q.steps.slice(0, 6);
  if (viz === "list" && type === "sessions" && q.with?.length) out.with = q.with;
  return out;
}

/** "0–100 ms", "1–2.5 s", "10 s+": a distribution's bar. */
export function bucketLabel(b: { from: number; to: number | null }): string {
  const one = (ms: number) => ms >= 1000 ? `${ms / 1000}` : `${ms}`;
  const unit = (ms: number) => ms >= 1000 ? "s" : "ms";
  if (b.to === null) return `${one(b.from)} ${unit(b.from)}+`;
  if (unit(b.from) === unit(b.to) || b.from === 0) return `${one(b.from)}–${one(b.to)} ${unit(b.to)}`;
  return `${b.from} ms–${one(b.to)} s`;
}

/** Each funnel step with its share of the first step and of the one before. */
export function funnelRates(steps: Array<{ name: string; sessions: number }>): Array<{ name: string; sessions: number; ofFirst: number | null; ofPrevious: number | null }> {
  const first = steps[0]?.sessions ?? 0;
  return steps.map((s, i) => ({
    ...s,
    ofFirst: first ? s.sessions / first : null,
    ofPrevious: i === 0 ? null : steps[i - 1].sessions ? s.sessions / steps[i - 1].sessions : null,
  }));
}

/** The search and group key of one of the app's own values: a feature flag
 * arrives as `flag.<name>`, an attribute as its bare name (`custom.<name>`). */
export function ownKey(attribute: string): string {
  return attribute.startsWith("flag.") ? attribute : `custom.${attribute}`;
}
