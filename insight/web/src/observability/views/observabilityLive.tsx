import { markRefreshPressed } from "../domain/observabilityRefresh.ts";
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type RefObject } from "react";
import { Icon } from "../components/Icon.tsx";
import { ago } from "../domain/staleAge.ts";
import { createSseParser, streamGivesUp, streamRetryDelay } from "../domain/liveStream.ts";

// Live data: an open page re-reads on a short beat, says when it last got an
// answer, and shows what changed, so a reader can see the data moving without
// pressing refresh. The beat comes from the server's live stream when it can
// (domain/liveStream.ts), and from a timer in the page when it cannot.

/** How often a live page re-reads: as often as agents send. The server caches answers for 5 seconds. */
export const LIVE_MS = 5_000;

/** The beats a reader can pick; the choice is kept per browser. */
export const LIVE_CHOICES = [5_000, 10_000, 15_000, 30_000, 60_000] as const;
const LIVE_KEY = "artemis.observability.live_ms";
const OLD_LIVE_KEY = "console_observability_live_ms";

function storedInterval() {
  try {
    const value = Number(localStorage.getItem(LIVE_KEY) ?? localStorage.getItem(OLD_LIVE_KEY));
    return (LIVE_CHOICES as readonly number[]).includes(value) ? value : LIVE_MS;
  } catch { return LIVE_MS; }
}

/** The reader's chosen re-read interval, shared by every live page. */
export function useLiveInterval() {
  const [intervalMs, setIntervalMs] = useState(storedInterval);
  const choose = useCallback((ms: number) => {
    setIntervalMs(ms);
    try { localStorage.setItem(LIVE_KEY, String(ms)); } catch { /* the choice is a convenience */ }
  }, []);
  return [intervalMs, choose] as const;
}

const intervalLabel = (ms: number) => ms >= 60_000 ? `${ms / 60_000}m` : `${ms / 1000}s`;

type LiveTracker = {
  begin: () => void;
  end: (ok: boolean) => void;
  /** A loader's data on screen is an older answer read at dataAt (null: fresh again, or gone). */
  stale?: (loader: number, dataAt: number | null) => void;
};

/** Page loaders report here, so the badge knows when an answer last arrived. */
export const ObsLiveContext = createContext<LiveTracker | null>(null);

export function useLiveTracker() {
  return useContext(ObsLiveContext);
}

/** Where the beat comes from: the server's live stream, or the page's own timer. */
export type LiveTransport = "stream" | "poll";

export type LiveStatus = {
  transport?: LiveTransport;
  enabled: boolean; loading: boolean; failed: boolean; updatedAt: number | null; beatAt: number; intervalMs: number;
  /** When the oldest older answer on screen was read, while newer ones are asked for (domain/staleAge.ts). */
  staleSince?: number | null;
};

export const reducedMotion = () => typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches === true;

const LIVE_STREAM_URL = "/api/v1/observability/live";

// An API without the stream (an older one) is asked once per visit, not by
// every page that opens.
let streamUnavailable = false;

/**
 * Follows the server's live stream while enabled and the browser tab is
 * visible, and calls onBeat on each beat. Says "stream" while the stream is
 * open; "poll" means the page should keep its own timer. A lost stream is
 * opened again after a wait that grows; a hidden tab closes it, so tabs in
 * the background hold no connection (a browser allows six per server over
 * HTTP/1.1).
 */
export function useLiveStream(intervalMs: number, enabled: boolean, onBeat: () => void): LiveTransport {
  const [open, setOpen] = useState(false);
  const [visible, setVisible] = useState(() => typeof document === "undefined" || document.visibilityState === "visible");
  const beat = useRef(onBeat);
  beat.current = onBeat;
  useEffect(() => {
    const seen = () => setVisible(document.visibilityState === "visible");
    document.addEventListener("visibilitychange", seen);
    return () => document.removeEventListener("visibilitychange", seen);
  }, []);
  useEffect(() => {
    setOpen(false);
    if (!enabled || !visible || streamUnavailable || typeof fetch === "undefined" || typeof TextDecoder === "undefined") return;
    const abort = new AbortController();
    let failures = 0;
    let retryTimer = 0;
    let hint: number | null = null;
    const connect = async () => {
      let status = 0;
      try {
        const response = await fetch(`${LIVE_STREAM_URL}?every=${intervalMs}`, {
          credentials: "same-origin", cache: "no-store", signal: abort.signal,
          headers: { Accept: "text/event-stream", "X-Artemis-Request": "1" },
        });
        status = response.status;
        if (!response.ok) throw new Error(`live stream answered ${status}`);
        // Something between here and the API that answers with a page
        // instead (a proxy's), or a browser that cannot stream a body.
        if (!response.body || !response.headers.get("Content-Type")?.startsWith("text/event-stream")) { streamUnavailable = true; return; }
        const reader = response.body.getReader();
        const decoder = new TextDecoder();
        const parser = createSseParser();
        for (;;) {
          const { value, done } = await reader.read();
          if (done) break;
          for (const event of parser.feed(decoder.decode(value, { stream: true }))) {
            if (event.event === "hello") { failures = 0; setOpen(true); }
            else if (event.event === "beat") beat.current();
          }
          hint = parser.retry() ?? hint;
        }
      } catch {
        if (abort.signal.aborted) return;
      }
      if (abort.signal.aborted) return;
      setOpen(false);
      // A stream the server ends on purpose (its age limit) after a good run
      // is opened again at once; a refusal or a failure waits.
      if (status !== 0 && streamGivesUp(status)) { streamUnavailable = true; return; }
      failures += 1;
      retryTimer = window.setTimeout(() => { void connect(); }, failures === 1 && status === 200 ? 0 : streamRetryDelay(failures, hint));
    };
    void connect();
    return () => { abort.abort(); window.clearTimeout(retryTimer); };
  }, [intervalMs, enabled, visible]);
  return open ? "stream" : "poll";
}

/** A tick that advances every intervalMs while enabled and the browser tab is visible. */
export function useLiveRefresh(intervalMs: number, enabled: boolean) {
  const [tick, setTick] = useState(0);
  const [beatAt, setBeatAt] = useState(() => Date.now());
  const [pending, setPending] = useState(0);
  const [failed, setFailed] = useState(false);
  const [updatedAt, setUpdatedAt] = useState<number | null>(null);
  // Loaders whose data on screen is an older answer, and when it was read.
  const [staleParts, setStaleParts] = useState<ReadonlyMap<number, number>>(() => new Map());
  // When the last read in flight answered: the next beat waits for it.
  const [idleAt, setIdleAt] = useState(() => Date.now());
  const refreshNow = useCallback(() => { setTick((v) => v + 1); setBeatAt(Date.now()); }, []);
  const busy = pending > 0;
  const busyNow = useRef(busy);
  busyNow.current = busy;
  useEffect(() => { if (!busy) setIdleAt(Date.now()); }, [busy]);
  // A server beat while the last reads still run is skipped, as the timer
  // waits for them: the next beat comes one interval later anyway.
  const transport = useLiveStream(intervalMs, enabled, useCallback(() => {
    if (!busyNow.current && document.visibilityState === "visible") refreshNow();
  }, [refreshNow]));
  const streaming = transport === "stream";
  useEffect(() => {
    // The stream beats while it is open; coming back to the tab reads at
    // once if a beat was missed, before the stream opens again.
    if (!enabled || !streaming) return;
    const back = () => { if (document.visibilityState === "visible" && Date.now() >= beatAt + intervalMs) refreshNow(); };
    document.addEventListener("visibilitychange", back);
    return () => document.removeEventListener("visibilitychange", back);
  }, [beatAt, intervalMs, enabled, streaming, refreshNow]);
  useEffect(() => {
    // A beat never starts while the last one's reads are still running: on a
    // long range they can take longer than the interval, and stacking them
    // only made every read slower. After a slow beat the next one also waits
    // half an interval, so the server is never read back to back.
    if (!enabled || busy || streaming) return;
    const due = Math.max(beatAt + intervalMs, idleAt + intervalMs / 2);
    // Each beat schedules the next, so Refresh now also restarts the countdown.
    const timer = window.setTimeout(() => { if (document.visibilityState === "visible") refreshNow(); }, Math.max(0, due - Date.now()));
    // A hidden tab waits; coming back reads at once.
    const back = () => { if (document.visibilityState === "visible" && Date.now() >= due) refreshNow(); };
    document.addEventListener("visibilitychange", back);
    return () => { window.clearTimeout(timer); document.removeEventListener("visibilitychange", back); };
  }, [beatAt, idleAt, intervalMs, enabled, busy, streaming, refreshNow]);
  const tracker = useMemo<LiveTracker>(() => ({
    begin: () => setPending((n) => n + 1),
    end: (ok) => {
      setPending((n) => Math.max(0, n - 1));
      setFailed(!ok);
      if (ok) setUpdatedAt(Date.now());
    },
    stale: (loader, dataAt) => setStaleParts((parts) => {
      if (dataAt === null ? !parts.has(loader) : parts.get(loader) === dataAt) return parts;
      const next = new Map(parts);
      if (dataAt === null) next.delete(loader); else next.set(loader, dataAt);
      return next;
    }),
  }), []);
  const staleSince = staleParts.size === 0 ? null : Math.min(...staleParts.values());
  const status: LiveStatus = { transport, enabled, loading: pending > 0, failed, updatedAt, beatAt, intervalMs, staleSince };
  return { tick, refreshNow, tracker, status };
}

/** The current time, re-read every everyMs. */
export function useNow(everyMs: number) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), everyMs);
    return () => window.clearInterval(timer);
  }, [everyMs]);
  return now;
}


/** Says whether the page is live and when it last got data; a bar runs to the next read. */
export function LiveBadge({ status, onRefresh, onToggle, onInterval }: { status: LiveStatus; onRefresh: () => void; onToggle?: () => void; onInterval?: (ms: number) => void }) {
  const now = useNow(1000);
  const since = status.updatedAt === null ? null : Math.max(0, Math.round((now - status.updatedAt) / 1000));
  // Older data on screen says how old it is until the newer answer comes.
  const staleFor = status.staleSince == null ? null : Math.max(0, Math.round((now - status.staleSince) / 1000));
  const state = !status.enabled ? "paused" : status.failed ? "failed" : status.loading || staleFor !== null ? "loading" : "live";
  const text = status.loading && since === null ? "Loading…"
    : staleFor !== null ? `Data from ${ago(staleFor)} · updating…`
    : status.loading ? "Updating…"
    : status.failed ? (since === null ? "Update failed" : `Part failed · rest ${ago(since)}`)
    : since === null ? "Waiting for data"
    : ago(since);
  const how = status.transport === "stream" ? "Streaming: the server says when new data is ready" : `Refreshing every ${intervalLabel(status.intervalMs)}`;
  const title = staleFor !== null ? `Showing the last answer, from ${ago(staleFor)}, while a newer one is read`
    : since === null ? (status.enabled ? how : undefined) : status.enabled ? `Last updated ${ago(since)} · ${how}` : `Last updated ${ago(since)}`;
  return <div className={`obs-live is-${state}${status.transport === "stream" ? " is-stream" : ""}`} title={title}>
    <span className="obs-live-dot" aria-hidden="true" />
    <span className="obs-live-label"><strong>{status.enabled ? "Live" : "Paused"}</strong><span aria-label={`Updated ${text}`}>{text}</span></span>
    {status.enabled && <span className="obs-live-progress" aria-hidden="true"><span key={status.beatAt} style={{ animationDuration: `${status.intervalMs}ms` }} /></span>}
    {onInterval && status.enabled && <select className="obs-live-interval" value={status.intervalMs} onChange={(event) => onInterval(Number(event.target.value))} aria-label="Refresh every" title="Refresh every">
      {LIVE_CHOICES.map((ms) => <option key={ms} value={ms}>{intervalLabel(ms)}</option>)}
    </select>}
    <button type="button" className={`btn btn-secondary obs-icon-btn${status.loading ? " is-spinning" : ""}`} onClick={() => { markRefreshPressed(); onRefresh(); }} title="Refresh now" aria-label="Refresh now"><Icon name="refresh" /></button>
    {onToggle && <button type="button" className="btn btn-secondary obs-live-toggle" onClick={onToggle} aria-pressed={!status.enabled} title={status.enabled ? "Freeze this range (stop following the current time)" : "Follow the current time again"}>{status.enabled ? "Pause" : "Resume"}</button>}
  </div>;
}

// --- Numbers that move ---

const NUMBER = /^(.*?)(-?\d[\d,]*(?:\.\d+)?)(.*)$/s;

type Parsed = { prefix: string; value: number; suffix: string; decimals: number; grouped: boolean };

export function parseNumber(text: string): Parsed | null {
  const match = NUMBER.exec(text);
  if (!match) return null;
  const digits = match[2];
  const value = Number(digits.replace(/,/g, ""));
  if (!Number.isFinite(value)) return null;
  const dot = digits.indexOf(".");
  return { prefix: match[1], value, suffix: match[3], decimals: dot < 0 ? 0 : digits.length - dot - 1, grouped: digits.includes(",") };
}

function formatLike(value: number, like: Parsed) {
  return like.grouped
    ? value.toLocaleString("en-US", { minimumFractionDigits: like.decimals, maximumFractionDigits: like.decimals })
    : value.toFixed(like.decimals);
}

/** Marks an element as just changed: a short highlight and, for numbers, which way it went. */
export function flash(element: Element, from: string | null, to: string) {
  const a = from === null ? null : parseNumber(from), b = parseNumber(to);
  const direction = a && b && a.suffix === b.suffix && a.value !== b.value ? (b.value > a.value ? "up" : "down") : null;
  element.classList.remove("obs-flash", "is-up", "is-down");
  // Restart the animation when a value changes again before the last one ended.
  void (element as HTMLElement).offsetWidth;
  element.classList.add("obs-flash");
  if (direction) element.classList.add(`is-${direction}`);
  window.setTimeout(() => element.classList.remove("obs-flash", "is-up", "is-down"), 1600);
}

/** Text whose number rolls from the old value to the new one, and flashes when it changes. */
export function AnimatedText({ text }: { text: string }) {
  const [shown, setShown] = useState(text);
  const previous = useRef(text);
  const box = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    const before = previous.current;
    previous.current = text;
    if (before === text) return;
    if (box.current) flash(box.current, before, text);
    const from = parseNumber(before), to = parseNumber(text);
    if (!from || !to || from.prefix !== to.prefix || from.suffix !== to.suffix || reducedMotion()) { setShown(text); return; }
    let frame = 0;
    const start = performance.now(), duration = 600;
    const step = (at: number) => {
      const k = Math.min(1, (at - start) / duration);
      const eased = 1 - (1 - k) ** 3;
      setShown(k < 1 ? `${to.prefix}${formatLike(from.value + (to.value - from.value) * eased, to)}${to.suffix}` : text);
      if (k < 1) frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(step);
    return () => cancelAnimationFrame(frame);
  }, [text]);
  return <span ref={box} className="obs-num">{shown}</span>;
}

/**
 * Highlights any value React rewrites in place under root (table cells, figures), so a
 * refresh shows what moved. New rows and pages are not text rewrites and stay quiet.
 */
export function useChangeHighlight(root: RefObject<HTMLElement | null>) {
  useEffect(() => {
    const element = root.current;
    if (!element || typeof MutationObserver === "undefined") return;
    const observer = new MutationObserver((records) => {
      const seen = new Set<Element>();
      for (const record of records) {
        if (record.type !== "characterData") continue;
        const target = record.target.parentElement;
        if (!target || target.closest(".obs-live, .obs-num, input, textarea, select, [data-no-flash]")) continue;
        const holder = target.closest("td, th, .obs-stat .obs-stat-value, strong, li") ?? target;
        // A cell that holds a whole description lights up only where it changed.
        const cell = (holder.textContent ?? "").length > 48 ? target : holder;
        if (seen.has(cell)) continue;
        seen.add(cell);
        flash(cell, record.oldValue, record.target.textContent ?? "");
      }
    });
    observer.observe(element, { subtree: true, characterData: true, characterDataOldValue: true });
    return () => observer.disconnect();
  }, [root]);
}
