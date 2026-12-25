import { useEffect, useState } from "react";
import type { ObservabilityApi, ObsMonitorInput, ObsMonitorTemplate, ObsWorkspace } from "../api/observability.ts";
import { previewMonitor, previewSentence } from "../domain/monitorPreview.ts";
import { ObsTimeContext, Segmented } from "./observabilityKit.tsx";
import { LoadError, TimeChart, usePageData, type ChartThreshold } from "./observabilityShared.tsx";
import { Skeleton } from "../components/Skeleton.tsx";

const SPANS = [["6h", "6 hours"], ["24h", "24 hours"], ["7d", "7 days"]] as const;
type Span = (typeof SPANS)[number][0];

/**
 * The value a monitor watches, against its thresholds, and how often those
 * would have fired. It follows the thresholds as they are typed; only what is
 * watched is read again.
 */
export function MonitorChart({ api, workspace, template, monitor, format, tick = 0 }: {
  api: ObservabilityApi; workspace: ObsWorkspace; template: ObsMonitorTemplate;
  monitor: Pick<ObsMonitorInput, "service" | "pattern" | "warn" | "critical" | "for_minutes">; format: (value: number) => string; tick?: number;
}) {
  const [span, setSpan] = useState<Span>("24h");
  // Not a query per keystroke while a service or a log text is typed.
  const [watched, setWatched] = useState({ service: monitor.service, pattern: monitor.pattern });
  useEffect(() => {
    const timer = window.setTimeout(() => setWatched({ service: monitor.service, pattern: monitor.pattern }), 500);
    return () => window.clearTimeout(timer);
  }, [monitor.service, monitor.pattern]);
  const waiting = template.pattern && !watched.pattern;
  const { data, error } = usePageData(async () => (waiting ? null : { key: template.key, ...(await api.monitorHistory(workspace.cluster, workspace.project, span, template.key, watched.service, watched.pattern)) }),
    [api, workspace.cluster, workspace.project, span, template.key, watched.service, watched.pattern, waiting, tick]);
  if (waiting) return null;
  if (error) return <LoadError message={error} />;
  if (!data || data.key !== template.key) return <Skeleton lines={4} />;
  if (!data.drawable) return <p className="muted obs-monitor-chart-note">This one is worked out from several readings at once, so there is no line to draw for it.</p>;

  const label = SPANS.find(([key]) => key === span)![1];
  const preview = previewMonitor(data.series, data.step_seconds, monitor.warn, monitor.critical, monitor.for_minutes);
  const thresholds: ChartThreshold[] = [];
  if (monitor.warn !== null && monitor.warn > 0) thresholds.push({ value: monitor.warn, label: "Warn", tone: "warn" });
  if (monitor.critical > 0) thresholds.push({ value: monitor.critical, label: "Critical", tone: "bad" });
  const cut = data.groups > data.series.length;
  return <div className="obs-monitor-chart">
    <div className="obs-monitor-chart-head">
      <p>{data.series.length ? <>{previewSentence(preview, label)}{preview.peak && <> The highest was {format(preview.peak.value)} on <b>{preview.peak.group}</b>.</>}</> : `Nothing was read in the last ${label}.`}</p>
      <Segmented label="Time shown" value={span} onChange={setSpan} options={SPANS} />
    </div>
    {/* Its own time, not the page's: dragging here must not move the page. */}
    {data.series.length > 0 && <ObsTimeContext.Provider value={null}>
      <TimeChart title={template.label} hint={cut ? `the ${data.series.length} highest of ${data.groups}` : undefined} series={data.series} rangeKey={span} format={format} thresholds={thresholds} />
    </ObsTimeContext.Provider>}
    {data.series.length > 0 && <small className="muted">One reading every {data.step_seconds < 3600 ? `${Math.round(data.step_seconds / 60)} min` : `${Math.round(data.step_seconds / 3600)} h`}, so a shorter spike can be missing{cut ? ", and only the groups shown are counted" : ""}. The monitor itself checks every minute.</small>}
  </div>;
}
