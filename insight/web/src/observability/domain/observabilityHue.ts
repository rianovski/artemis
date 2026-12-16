/**
 * A metric's own colour (owner, 2026-11-13: "se-observability banget", not rigid):
 * the golden signals as a monitoring product colours them. Read from a label, so a
 * tile, a sparkline, a one-line chart and a table column of the same kind of number
 * wear the same hue. Identities, not states: thresholds still own amber and red edges.
 */
export type MetricHue = "throughput" | "errors" | "latency" | "saturation" | "count";

export const METRIC_HUES: Record<MetricHue, string> = {
  throughput: "var(--obs-hue-throughput)", errors: "var(--obs-hue-errors)", latency: "var(--obs-hue-latency)",
  saturation: "var(--obs-hue-saturation)", count: "var(--obs-hue-count)",
};

/** A chart's hue: its title decides when it names a metric ("Duration",
 * "Errors"); the series name (a service, a check: "DemoShop SIT") only when
 * the title is generic, so a name's own words do not colour the chart. */
export function chartHue(title: string, seriesName: string): MetricHue {
  const own = metricHue(title);
  return own !== "count" ? own : metricHue(`${title} ${seriesName}`);
}

export function metricHue(label: string): MetricHue {
  const l = label.toLowerCase();
  if (/error|fail|crash|\banrs?\b|5xx|4xx|exception|issue|signal|\bcves?\b|vulnerab|finding|restart|\boom|drop|critical|poor/.test(l)) return "errors";
  if (/p\d\d|latency|duration|start|ttfd|ttid|time|slow|frozen|hang|apdex|wait|lag|average|avg|mean|median|worst/.test(l)) return "latency";
  if (/cpu|memory|disk|saturat|throttl|usage|load|pressure|storage|cores|bytes|network|traffic|size|rx|tx|limit|request.*(cpu|mem)/.test(l)) return "saturation";
  if (/request|rps|\/s|throughput|calls|sessions|views|rate|events|spans|logs|queries|hits|count|occurrence/.test(l)) return "throughput";
  return "count";
}
