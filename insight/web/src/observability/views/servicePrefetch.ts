// The service preview reads three answers that take the server a few seconds
// the first time and milliseconds after (it keeps them). Pointing at a service
// starts those reads, as Datadog warms a panel before it opens; the panel then
// takes the answer already on its way instead of asking again.
import type { ObservabilityApi, ObsOverview, ObsServiceDetail, ObsServiceInsights, ObsServiceLinks, ObsServiceRow, ObsWorkspace } from "../api/observability.ts";
import { isPending } from "../domain/staleAge.ts";

/** How long a read started early stays usable: well inside one live refresh of the server's cache. */
const KEEP_MS = 15_000;

const started = new Map<string, { at: number; answer: Promise<unknown> }>();

function once<T>(key: string, read: () => Promise<T>): Promise<T> {
  const now = Date.now();
  for (const [k, v] of started) if (now - v.at > KEEP_MS) started.delete(k);
  const hit = started.get(key);
  if (hit) return hit.answer as Promise<T>;
  const answer = read();
  // A failed early read is not kept: the panel asks again itself.
  answer.catch(() => started.delete(key));
  // Nor is a part of an answer: asked again, the server has more by then.
  answer.then((value) => { if (isPending(value)) started.delete(key); }, () => undefined);
  started.set(key, { at: now, answer });
  return answer;
}

const keyOf = (part: string, w: ObsWorkspace, range: string, service: string) => `${part}|${w.cluster}|${w.project}|${range}|${service}`;

export const previewReads = {
  detail: (api: ObservabilityApi, w: ObsWorkspace, range: string, service: string) =>
    once<ObsServiceDetail>(keyOf("detail", w, range, service), () => api.service(w.cluster, w.project, service, range)),
  links: (api: ObservabilityApi, w: ObsWorkspace, range: string, service: string) =>
    once<ObsServiceLinks>(keyOf("links", w, range, service), () => api.serviceLinks(w.cluster, w.project, range, service)),
  insights: (api: ObservabilityApi, w: ObsWorkspace, range: string, service: string) =>
    once<ObsServiceInsights>(keyOf("insights", w, range, service), () => api.serviceInsights(w.cluster, w.project, range, service)),
};

/** Start the preview's reads; errors are left for the panel to show. */
export function warmPreview(api: ObservabilityApi, w: ObsWorkspace, range: string, service: string): void {
  for (const read of [previewReads.detail, previewReads.links, previewReads.insights]) read(api, w, range, service).catch(() => undefined);
}

/** Hover or focus for this long before reading: a pointer passing over a list starts nothing. */
export const WARM_AFTER_MS = 150;

// The service list on screen: a preview opened from it starts on its row at once.
let listed: { key: string; overview: ObsOverview } | null = null;

/** The list page hands over the overview it shows. */
export function rememberList(w: ObsWorkspace, range: string, overview: ObsOverview): void {
  listed = { key: `${w.cluster}|${w.project}|${range}`, overview };
}

/** The listed row of a service, when the list on screen is for the same workspace and range. */
export function listedRow(w: ObsWorkspace, range: string, service: string): ObsServiceRow | null {
  if (!listed || listed.key !== `${w.cluster}|${w.project}|${range}`) return null;
  return listed.overview.services.find((r) => r.name === service) ?? null;
}
