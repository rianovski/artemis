// What a trace row calls the request. Tempo's root name is often the bare
// method ("GET"); the matched span's route says which request it was.
import type { ObsTraceSummary } from "../api/observability.ts";

const METHOD = /^(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)$/;

export function traceLabel(t: Pick<ObsTraceSummary, "root_name" | "span_name" | "route">): string {
  const name = t.span_name || t.root_name || "";
  if (t.route) {
    const method = METHOD.test(name) ? name : METHOD.test(t.root_name) ? t.root_name : "";
    return method ? `${method} ${t.route}` : name && !name.includes(t.route) ? `${name} ${t.route}` : name || t.route;
  }
  return name.length > (t.root_name ?? "").length ? name : t.root_name || name || "-";
}
