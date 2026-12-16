import { useEffect, useMemo, useRef, useState } from "react";
import { bytes, ms } from "./observabilityShared.tsx";
import type { FlameBox, FlameData } from "../domain/observabilityProfile.ts";

const ROW = 22;

/** A value in the profile's unit. */
export function profileValue(value: number, unit: string): string {
  if (unit === "bytes") return bytes(value);
  if (unit === "count") return Math.round(value).toLocaleString("en-GB");
  return ms(value / 1e6);
}

/** Self-time colouring: one hue, darker as a frame burns more itself. */
export function shadeToken(box: FlameBox, total: number): string {
  const share = box.self / (total || 1);
  return share >= 0.1 ? "--blue-500" : share >= 0.03 ? "--blue-400" : share >= 0.005 ? "--blue-200" : "--blue-100";
}

export interface FlameGraphProps {
  data: FlameData;
  /** CSS token for a frame; the default shades by self time. */
  color?: (name: string, box: FlameBox) => string | null;
  highlight?: string | null;
  dimOthers?: boolean;
  search?: string;
  onSelect?: (name: string) => void;
  /** Called with a collapsed box's group instead of zooming. */
  onExpand?: (group: string) => void;
  unit?: string;
  /** Scale for the tooltip's value, e.g. to per minute. */
  perMinute?: number;
  note?: (name: string) => string | null;
}

/** A flame graph on a canvas, so thousands of frames stay smooth. Clicking zooms. */
export function FlameGraph({ data, color, highlight, dimOthers, search, onSelect, onExpand, unit = "nanoseconds", perMinute, note }: FlameGraphProps) {
  const wrap = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const [width, setWidth] = useState(0);
  const [zoom, setZoom] = useState<FlameBox | null>(null);
  const [tip, setTip] = useState<{ x: number; y: number; node: FlameBox } | null>(null);
  const root = data.nodes.find((n) => n.level === 0);
  // A zoom belongs to one picture: a new profile or filter starts whole.
  useEffect(() => { setZoom(null); setTip(null); }, [data]);
  useEffect(() => {
    if (!wrap.current) return;
    setWidth(wrap.current.clientWidth);
    if (typeof ResizeObserver === "undefined") return;
    const watcher = new ResizeObserver(() => setWidth(wrap.current?.clientWidth ?? 0));
    watcher.observe(wrap.current);
    return () => watcher.disconnect();
  }, []);
  const focus = zoom ?? root;
  const needle = search?.trim().toLowerCase() ?? "";
  const shown = useMemo(() => {
    if (!focus || !width) return [];
    return data.nodes.flatMap((n) => {
      const below = n.level >= focus.level && n.start >= focus.start && n.start + n.total <= focus.start + focus.total;
      const above = n.level < focus.level && n.start <= focus.start && n.start + n.total >= focus.start + focus.total;
      if (!below && !above) return [];
      const x = above ? 0 : ((n.start - focus.start) / focus.total) * width;
      const w = above ? width : (n.total / focus.total) * width;
      return w < 0.5 ? [] : [{ node: n, x, w, above }];
    });
  }, [data.nodes, focus, width]);
  const depth = shown.reduce((max, box) => Math.max(max, box.node.level + 1), 1);
  const height = depth * ROW;
  useEffect(() => {
    const element = canvas.current;
    const context = element?.getContext("2d");
    if (!element || !context || !width) return;
    const ratio = window.devicePixelRatio || 1;
    element.width = width * ratio;
    element.height = height * ratio;
    context.setTransform(ratio, 0, 0, ratio, 0, 0);
    context.clearRect(0, 0, width, height);
    const styles = getComputedStyle(element);
    const token = (name: string) => styles.getPropertyValue(name).trim();
    const onSoft = token("--text-primary");
    const onStrong = token("--neutral-950");
    context.textBaseline = "middle";
    for (const { node, x, w, above } of shown) {
      const name = data.names[node.name] ?? "?";
      const folded = (node.frames ?? 1) > 1;
      const hit = highlight && dimOthers ? name === highlight : needle ? name.toLowerCase().includes(needle) : true;
      const fill = node.level === 0 || above ? "--neutral-200" : color?.(name, node) ?? shadeToken(node, data.total);
      context.globalAlpha = above ? 0.5 : hit || node.level === 0 ? 1 : 0.2;
      context.fillStyle = token(fill);
      context.beginPath();
      context.roundRect(x, node.level * ROW, Math.max(w - 1, 0.5), ROW - 1, w > 6 ? 2 : 0);
      context.fill();
      if (highlight === name) {
        context.strokeStyle = token("--accent-color");
        context.lineWidth = 2;
        context.strokeRect(x + 1, node.level * ROW + 1, Math.max(w - 3, 0.5), ROW - 3);
      }
      if (w > 22) {
        context.save();
        context.beginPath();
        context.rect(x + 4, node.level * ROW, w - 8, ROW);
        context.clip();
        // 400 and 500 are bright in both themes, the soft steps follow the theme.
        context.fillStyle = /-(400|500)$/.test(fill) ? onStrong : onSoft;
        context.font = `${folded ? "italic " : ""}11.5px ui-monospace, SFMono-Regular, Menlo, monospace`;
        context.fillText(folded ? `› ${name}` : name, x + 4, node.level * ROW + ROW / 2);
        context.restore();
      }
    }
    context.globalAlpha = 1;
  }, [shown, width, height, data.names, data.total, color, highlight, dimOthers, needle]);
  if (!root || !focus || !root.total) return <p className="muted obs-empty">The profile is empty in this range.</p>;
  const boxAt = (event: React.MouseEvent<HTMLCanvasElement>) => {
    const rect = event.currentTarget.getBoundingClientRect();
    const px = event.clientX - rect.left;
    const level = Math.floor((event.clientY - rect.top) / ROW);
    return { box: shown.find((b) => b.node.level === level && px >= b.x && px < b.x + b.w), px, py: event.clientY - rect.top };
  };
  const tipName = tip ? data.names[tip.node.name] ?? "?" : "";
  const tipFolded = tip && (tip.node.frames ?? 1) > 1;
  const tipNote = tip && note ? note(tipName) : null;
  return <div className="obs-flame-scroll" ref={wrap}>
    {zoom && <button type="button" className="btn btn-secondary obs-flame-reset" onClick={() => setZoom(null)}>Reset zoom</button>}
    <canvas ref={canvas} className="obs-flame-paint" style={{ width: `${width}px`, height: `${height}px` }} role="img" aria-label={`Flame graph with ${shown.length} frames. The function lists hold the same data as text.`}
      onMouseMove={(event) => { const { box, px, py } = boxAt(event); setTip(box ? { x: px, y: py, node: box.node } : null); }}
      onMouseLeave={() => setTip(null)}
      onClick={(event) => {
        const { box } = boxAt(event);
        if (!box) return;
        if ((box.node.frames ?? 1) > 1 && onExpand && box.node.group) { onExpand(box.node.group); return; }
        setZoom(box.node.level === 0 ? null : box.node);
        if (box.node.level > 0) onSelect?.(data.names[box.node.name] ?? "");
      }} />
    {tip && <div className="obs-flame-tip" style={{ left: Math.min(tip.x + 12, Math.max(0, width - 320)), top: tip.y + 14 }}>
      <code>{tipName}</code>
      <span>{profileValue(perMinute ? tip.node.total * perMinute : tip.node.total, unit)}{perMinute ? " per minute" : ""} ({((100 * tip.node.total) / root.total).toFixed(1)}% of profile), {((100 * tip.node.self) / root.total).toFixed(1)}% self</span>
      {tipNote && <span>{tipNote}</span>}
      {tipFolded && <em>Click to expand {tip.node.frames} frames</em>}
    </div>}
  </div>;
}
