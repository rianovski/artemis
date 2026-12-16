import { useMemo, useState } from "react";
import type { ObsHeatmap } from "../api/observability.ts";
import { bucketRange, cellOpacity, heatmapLayout } from "../domain/observabilityCompare.ts";
import { ms, timeLabel } from "./observabilityShared.tsx";

// Phase 15.3: the latency histogram over time. Time runs across, the duration
// bucket up; a darker cell is more requests (log scale). It scrolls sideways
// inside its own box on a narrow screen, never the page.

const ROW = 14;
/** Narrowest a column gets before the box scrolls. */
const COLUMN = 5;

export function LatencyHeatmap({ heatmap, rangeKey }: { heatmap: ObsHeatmap; rangeKey: string }) {
  const layout = useMemo(() => heatmapLayout(heatmap), [heatmap]);
  const [hover, setHover] = useState<{ col: number; row: number; x: number; y: number; w: number } | null>(null);
  const label = timeLabel(rangeKey);
  const { columns, rows, max } = layout;
  if (!columns || !rows) return null;
  const total = heatmap.points.reduce((sum, p) => sum + p.counts.reduce((a, c) => a + c, 0), 0);
  const point = hover ? heatmap.points[hover.col] : null;
  const ticks = Array.from({ length: Math.min(5, columns) }, (_, i) => Math.round((i * (columns - 1)) / Math.max(1, Math.min(5, columns) - 1)));
  const rowLabel = (row: number) => bucketRange(heatmap.buckets_ms, row, ms);
  return <div className="obs-heatmap">
    <div className="obs-heatmap-axis" style={{ height: rows * ROW }} aria-hidden="true">
      {heatmap.buckets_ms.map((upper, i) => <span key={i} style={{ height: ROW }}>{upper === null ? `> ${ms(heatmap.buckets_ms[i - 1] ?? 0)}` : ms(upper)}</span>).reverse()}
    </div>
    <div className="obs-heatmap-scroll">
      <div className="obs-heatmap-inner" style={{ width: `max(100%, ${columns * COLUMN}px)` }}>
        <svg viewBox={`0 0 ${columns} ${rows}`} preserveAspectRatio="none" style={{ height: rows * ROW }} role="img"
          aria-label={`Latency heatmap: ${Math.round(total).toLocaleString("en-GB")} requests in ${columns} steps across ${rows} duration buckets`}
          onMouseLeave={() => setHover(null)}
          onMouseMove={(e) => {
            const box = e.currentTarget.getBoundingClientRect();
            const col = Math.min(columns - 1, Math.max(0, Math.floor(((e.clientX - box.left) / box.width) * columns)));
            const row = rows - 1 - Math.min(rows - 1, Math.max(0, Math.floor(((e.clientY - box.top) / box.height) * rows)));
            setHover({ col, row, x: e.clientX - box.left, y: e.clientY - box.top, w: box.width });
          }}>
          {heatmap.points.map((p, col) => p.counts.map((count, row) => count > 0
            ? <rect key={`${col}:${row}`} x={col} y={rows - 1 - row} width={1} height={1} fill="var(--accent-color)" fillOpacity={cellOpacity(count, max)} shapeRendering="crispEdges" />
            : null))}
          {hover && <rect x={hover.col} y={rows - 1 - hover.row} width={1} height={1} fill="none" stroke="var(--text-primary)" strokeWidth={1} vectorEffect="non-scaling-stroke" />}
        </svg>
        <div className="obs-heatmap-ticks" aria-hidden="true">{ticks.map((col, i) => <span key={`${col}:${i}`} style={{ left: `${((col + 0.5) / columns) * 100}%` }}>{label(heatmap.points[col].t)}</span>)}</div>
        {hover && point && <div className="obs-chart-tooltip obs-heatmap-tip" role="status" style={{ left: Math.max(0, Math.min(hover.x + 12, hover.w - 200)), top: Math.max(0, hover.y - 56) }}>
          <b>{label(point.t)}</b>
          <div><span>{rowLabel(hover.row)}</span><strong>{Math.round(point.counts[hover.row]).toLocaleString("en-GB")} requests</strong></div>
        </div>}
      </div>
    </div>
    <div className="obs-heatmap-key" aria-hidden="true"><small className="muted">fewer requests</small><span /><small className="muted">more</small></div>
  </div>;
}
