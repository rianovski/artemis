import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { LoadProgress, type LoadSnapshot } from "../domain/loadProgress.ts";

/** One progress for the whole page: every section placeholder reports to it. */
export const loadProgress = new LoadProgress({ storage: typeof window !== "undefined" ? safeStorage() : undefined });

function safeStorage() {
  try {
    return window.localStorage;
  } catch {
    return undefined;
  }
}

/** Which page a section belongs to, so each learns its own time. */
function pageKey() {
  if (typeof window === "undefined") return "";
  const params = new URLSearchParams(window.location.search);
  return `${window.location.pathname}|${params.get("view") ?? "home"}|${params.get("stab") ?? ""}|${params.get("tab") ?? ""}`;
}

/** Re-renders every everyMs while on. */
function useTicker(on: boolean, everyMs: number) {
  const [, setBeat] = useState(0);
  useEffect(() => {
    if (!on) return;
    const timer = window.setInterval(() => setBeat((n) => n + 1), everyMs);
    return () => window.clearInterval(timer);
  }, [on, everyMs]);
}

/**
 * Counts the calling section as loading while it is mounted, and returns its
 * own share done (0-100), moving while it waits.
 */
export function useLoadPiece(label: string, lines: number): number {
  const [key] = useState(() => `${pageKey()}|${label}|${lines}`);
  const id = useRef<number | null>(null);
  // Before paint, so the bar counts the section from its first frame.
  useLayoutEffect(() => {
    const mine = loadProgress.begin(key);
    id.current = mine;
    return () => { loadProgress.end(mine); id.current = null; };
  }, [key]);
  useTicker(true, 150);
  return id.current === null ? 0 : loadProgress.piecePercent(id.current);
}

const SHOW_AFTER_MS = 250;
const HOLD_DONE_MS = 450;

function useSnapshot(): LoadSnapshot {
  // The snapshot moves with time, not only on events: read it fresh each render.
  useSyncExternalStore((listener) => loadProgress.subscribe(listener), () => loadProgress.snapshot().done + "/" + loadProgress.snapshot().total);
  return loadProgress.snapshot();
}

/**
 * The page's loading bar: a thin line along the top and a chip with the share
 * and how many sections are in, shown only for a load long enough to see.
 */
export function LoadProgressBar() {
  const snap = useSnapshot();
  const complete = snap.active && snap.done === snap.total;
  useTicker(snap.active && !complete, 100);
  const [, setNow] = useState(0);
  // Show only a wave that lasts; keep a finished one a moment so 100% is seen.
  useEffect(() => {
    if (!snap.active) return;
    const age = Date.now() - snap.startedAt;
    if (age < SHOW_AFTER_MS && !complete) {
      const timer = window.setTimeout(() => setNow(Date.now()), SHOW_AFTER_MS - age);
      return () => window.clearTimeout(timer);
    }
    if (complete) {
      const timer = window.setTimeout(() => loadProgress.settle(), HOLD_DONE_MS);
      return () => window.clearTimeout(timer);
    }
  }, [snap.active, snap.startedAt, complete]);
  const visible = snap.active && Date.now() - snap.startedAt >= SHOW_AFTER_MS;
  const fading = visible && complete;
  return <div className={`obs-load${visible ? " is-on" : ""}${fading ? " is-done" : ""}`} aria-hidden={!visible}>
    <div className="obs-load-line" role="progressbar" aria-label="Loading data" aria-valuemin={0} aria-valuemax={100} aria-valuenow={snap.percent}>
      <span style={{ width: `${snap.percent}%` }} />
    </div>
    {visible && <div className="obs-load-chip" role="status">
      <span className="obs-load-ring" style={{ ["--p" as string]: `${snap.percent}` }} aria-hidden="true" />
      <strong>{snap.percent}%</strong>
      <span>{complete ? "Loaded" : "Loading data"} · {snap.done}/{snap.total} {snap.total === 1 ? "section" : "sections"}</span>
    </div>}
  </div>;
}
