import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import type { ObservabilityApi, ObsMobileEvent, ObsMobileReplaySegment, ObsWorkspace } from "../api/observability.ts";
import { frameAt, idleRanges, resourcesOf, safeColor, skipIdle, timeline, touchesAt, type ReplayRecord, type ReplaySegmentData, type Wireframe } from "../domain/mobileReplay.ts";
import { Skeleton } from "../components/Skeleton.tsx";
import { EmptyState } from "./observabilityShared.tsx";
import { groupEvents, type TimedEvent } from "../domain/mobileRecordings.ts";
import { eventFacts, offlineRanges } from "../domain/mobileTroubleshoot.ts";
import { ControlMark, EventMark } from "./mobileBrand.tsx";

// The session replay player, laid out as Datadog's Session Replay: the
// wireframes (what the SDK recorded, text already masked on the device) drawn
// on a black stage, a pink timeline with the session's events as dots above
// it, dark controls, and beside it the events grouped by screen; clicking an
// event seeks there.
/**
 * startAt (epoch ms): open ten seconds before it, e.g. a crash (Mobile M4).
 * aside: what the panel beside the player shows above the events (the
 * session's details); tall: the full-page player.
 */
/** What a tab beside the player needs to drive it. */
export type ReplayControl = { seek: (ms: number) => void; at: number; start: number; end: number; events: TimedEvent[] };
type Props = { api: ObservabilityApi; workspace: ObsWorkspace; range: string; app: string; session: string; events: ObsMobileEvent[]; startAt?: number;
  aside?: ReactNode | ((control: ReplayControl) => ReactNode); tall?: boolean; hideEvents?: boolean; onTrace?: (id: string) => void };

const BATCH = 12;
const JUMP = 10_000;
const SPEEDS = [1, 2, 4, 8] as const;

const clock = (ms: number) => {
  const s = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
};

function token(name: string, fallback: string) {
  if (typeof document === "undefined") return fallback;
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim() || fallback;
}

function roundRect(ctx: CanvasRenderingContext2D, x: number, y: number, w: number, h: number, r: number) {
  const radius = Math.max(0, Math.min(r, w / 2, h / 2));
  ctx.beginPath();
  ctx.moveTo(x + radius, y);
  ctx.arcTo(x + w, y, x + w, y + h, radius);
  ctx.arcTo(x + w, y + h, x, y + h, radius);
  ctx.arcTo(x, y + h, x, y, radius);
  ctx.arcTo(x, y, x + w, y, radius);
  ctx.closePath();
}

function draw(ctx: CanvasRenderingContext2D, records: ReplayRecord[], at: number, images: Map<string, HTMLImageElement>, cssWidth: number) {
  const frame = frameAt(records, at);
  const dpr = window.devicePixelRatio || 1;
  const muted = token("--bg-secondary", "#f4f6fa");
  const line = token("--border-color", "#dbe3ec");
  const text = token("--text-primary", "#172b43");
  const subtle = token("--text-secondary", "#4d5f76");
  const accent = token("--accent-color", "#1f6fe0");
  if (!frame) {
    ctx.canvas.width = cssWidth * dpr;
    ctx.canvas.height = cssWidth * 2 * dpr;
    ctx.fillStyle = muted;
    ctx.fillRect(0, 0, ctx.canvas.width, ctx.canvas.height);
    return;
  }
  const scale = cssWidth / frame.width;
  ctx.canvas.width = Math.round(frame.width * scale * dpr);
  ctx.canvas.height = Math.round(frame.height * scale * dpr);
  ctx.setTransform(scale * dpr, 0, 0, scale * dpr, 0, 0);
  // The screen behind the app's own boxes (its window background is one).
  ctx.fillStyle = token("--bg-card", "#ffffff");
  ctx.fillRect(0, 0, frame.width, frame.height);
  for (const w of frame.wireframes) drawOne(ctx, w, images, { muted, line, text, subtle });
  for (const t of touchesAt(records, at)) {
    const age = (at - t.t) / 600;
    ctx.globalAlpha = Math.max(0.15, 1 - age);
    ctx.fillStyle = accent;
    ctx.beginPath();
    ctx.arc(t.x, t.y, (t.a === "down" ? 22 : 16) * frame.density, 0, Math.PI * 2);
    ctx.fill();
    ctx.globalAlpha = 1;
  }
}

function drawOne(ctx: CanvasRenderingContext2D, w: Wireframe, images: Map<string, HTMLImageElement>, c: { muted: string; line: string; text: string; subtle: string }) {
  ctx.save();
  if (w.clip) {
    ctx.beginPath();
    ctx.rect(w.x + w.clip[0], w.y + w.clip[1], Math.max(0, w.w - w.clip[0] - w.clip[2]), Math.max(0, w.h - w.clip[1] - w.clip[3]));
    ctx.clip();
  }
  const bg = safeColor(w.bg);
  const border = safeColor(w.bc);
  if (w.t === "placeholder") {
    ctx.fillStyle = c.muted;
    roundRect(ctx, w.x, w.y, w.w, w.h, w.r ?? 0);
    ctx.fill();
    ctx.strokeStyle = c.line;
    ctx.lineWidth = 2;
    ctx.stroke();
    if (w.lbl && w.h > 24) {
      ctx.fillStyle = c.subtle;
      ctx.font = `${Math.min(28, w.h / 3)}px system-ui, sans-serif`;
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      ctx.fillText(w.lbl, w.x + w.w / 2, w.y + w.h / 2, w.w - 8);
    }
    ctx.restore();
    return;
  }
  if (bg) {
    ctx.fillStyle = bg;
    roundRect(ctx, w.x, w.y, w.w, w.h, w.r ?? 0);
    ctx.fill();
  }
  if (border && (w.bw ?? 0) > 0) {
    ctx.strokeStyle = border;
    ctx.lineWidth = w.bw ?? 1;
    roundRect(ctx, w.x, w.y, w.w, w.h, w.r ?? 0);
    ctx.stroke();
  }
  if (w.t === "input" && !border) {
    ctx.strokeStyle = c.line;
    ctx.lineWidth = 2;
    roundRect(ctx, w.x, w.y, w.w, w.h, w.r ?? 8);
    ctx.stroke();
  }
  if (w.t === "image") {
    const img = w.img ? images.get(w.img) : undefined;
    if (img && img.complete && img.naturalWidth) ctx.drawImage(img, w.x, w.y, w.w, w.h);
    else { ctx.fillStyle = c.muted; ctx.fillRect(w.x, w.y, w.w, w.h); }
  }
  if (w.ck !== undefined) {
    const size = Math.min(w.h, 48);
    ctx.strokeStyle = c.subtle;
    ctx.lineWidth = 3;
    ctx.strokeRect(w.x + 4, w.y + (w.h - size) / 2, size - 8, size - 8);
    if (w.ck) { ctx.fillStyle = c.subtle; ctx.fillRect(w.x + 10, w.y + (w.h - size) / 2 + 6, size - 20, size - 20); }
  }
  if (w.tx) {
    const size = w.ts && w.ts > 0 ? w.ts : 36;
    ctx.fillStyle = safeColor(w.tc) ?? c.text;
    ctx.font = `${size}px system-ui, sans-serif`;
    ctx.textBaseline = "middle";
    const align = w.ta === "center" ? "center" : w.ta === "end" || w.ta === "right" ? "right" : "left";
    ctx.textAlign = align;
    const pad = w.t === "input" ? 16 : 0;
    const x = align === "center" ? w.x + w.w / 2 : align === "right" ? w.x + w.w - pad : w.x + pad;
    const lines = w.tx.split("\n");
    const lh = size * 1.25;
    const top = w.y + w.h / 2 - ((lines.length - 1) * lh) / 2;
    lines.slice(0, Math.max(1, Math.floor(w.h / lh) || 1)).forEach((text, i) => ctx.fillText(text, x, top + i * lh, Math.max(1, w.w - pad * 2)));
  }
  ctx.restore();
}

export function MobileReplay({ api, workspace, range, app, session, events, startAt, aside, tall, hideEvents, onTrace }: Props) {
  const [index, setIndex] = useState<ObsMobileReplaySegment[] | null>(null);
  const [data, setData] = useState<ReplaySegmentData[]>([]);
  const [error, setError] = useState("");
  const [at, setAt] = useState(0);
  const [playing, setPlaying] = useState(false);
  const [speed, setSpeed] = useState<(typeof SPEEDS)[number]>(1);
  const [skip, setSkip] = useState(true);
  const [find, setFind] = useState("");
  const [expanded, setExpanded] = useState<number | null>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const stage = useRef<HTMLDivElement>(null);
  const root = useRef<HTMLDivElement>(null);
  const [stageSize, setStageSize] = useState({ w: 0, h: 0 });

  // The index first, then the segments a batch at a time, oldest first.
  useEffect(() => {
    let live = true;
    setIndex(null); setData([]); setError(""); setPlaying(false);
    (async () => {
      try {
        const list = await api.mobileReplay(workspace.cluster, workspace.project, range, app, session);
        if (!live) return;
        setIndex(list.segments);
        const seqs = list.segments.map((s) => s.seq);
        for (let i = 0; i < seqs.length && live; i += BATCH) {
          const part = await api.mobileReplayData(workspace.cluster, workspace.project, range, app, session, seqs[i], seqs[Math.min(i + BATCH, seqs.length) - 1]);
          if (!live) return;
          setData((prev) => [...prev, ...part.segments.flatMap((s) => (s.data ? [s.data] : []))]);
        }
      } catch (e) {
        if (live) setError(e instanceof Error ? e.message : "The replay could not be read.");
      }
    })();
    return () => { live = false; };
  }, [api, workspace.cluster, workspace.project, range, app, session]);

  const records = useMemo(() => timeline(data), [data]);
  const images = useMemo(() => {
    const out = new Map<string, HTMLImageElement>();
    for (const [hash, url] of Object.entries(resourcesOf(data))) { const img = new Image(); img.src = url; out.set(hash, img); }
    return out;
  }, [data]);
  const idle = useMemo(() => idleRanges(records), [records]);
  // Without a recording the events alone set the session's span.
  const eventTimes = useMemo(() => events.map((e) => Date.parse(e.time)).filter(Number.isFinite), [events]);
  const bare = index !== null && !index.length && eventTimes.length > 0;
  const start = records[0]?.t ?? (bare ? Math.min(...eventTimes) : 0);
  const end = index?.length ? Math.max(...index.map((s) => s.end)) : bare ? Math.max(...eventTimes) : records[records.length - 1]?.t ?? 0;
  const span = Math.max(1, end - start);

  // Open at the start, or ten seconds before startAt once the segments that
  // hold that moment have loaded (they arrive oldest first).
  const seeked = useRef(false);
  useEffect(() => { seeked.current = false; }, [session, startAt]);
  const loaded = records[records.length - 1]?.t ?? 0;
  useEffect(() => {
    if (!start) return;
    if (startAt && !seeked.current) {
      const target = Math.max(start, startAt - 10_000);
      if (loaded >= target || (index && data.length >= index.length)) { seeked.current = true; setAt(Math.min(target, loaded || target)); return; }
    }
    if (!at) setAt(start);
  }, [start, at, startAt, loaded, index, data.length]);

  useEffect(() => {
    if (!playing) return;
    let last = performance.now();
    let frame = 0;
    const tick = (now: number) => {
      setAt((prev) => {
        let next = prev + (now - last) * speed;
        if (skip) next = skipIdle(next, idle);
        if (next >= end) { setPlaying(false); return end; }
        return next;
      });
      last = now;
      frame = requestAnimationFrame(tick);
    };
    frame = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(frame);
  }, [playing, speed, skip, idle, end]);

  // The device fills the stage's height, as wide as its own proportions allow.
  useEffect(() => {
    const el = stage.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const watch = new ResizeObserver(([entry]) => setStageSize({ w: entry.contentRect.width, h: entry.contentRect.height }));
    watch.observe(el);
    return () => watch.disconnect();
  }, [index]);

  useEffect(() => {
    const ctx = canvas.current?.getContext("2d");
    if (!ctx || !canvas.current) return;
    const frame = frameAt(records, at);
    const ratio = frame ? frame.width / frame.height : 0.48;
    const room = { w: Math.max(160, (stageSize.w || 360) - 24), h: Math.max(240, (stageSize.h || 640) - 24) };
    const width = Math.round(Math.min(room.w, room.h * ratio));
    canvas.current.style.width = `${width}px`;
    draw(ctx, records, at, images, width);
    canvas.current.style.height = `${canvas.current.height / (window.devicePixelRatio || 1)}px`;
  }, [records, at, images, stageSize]);

  const timed: TimedEvent[] = useMemo(() => events.map((e) => ({ ...e, ms: Date.parse(e.time) })).filter((e) => e.ms >= start && e.ms <= end).sort((a, b) => a.ms - b.ms), [events, start, end]);
  const groups = useMemo(() => groupEvents(timed, find), [timed, find]);
  const offline = useMemo(() => offlineRanges(timed, end), [timed, end]);
  // The screens in the order they were shown, for the screen picker.
  const views = useMemo(() => (index ?? []).filter((s, i, all) => s.screen && (i === 0 || all[i - 1].screen !== s.screen)), [index]);
  const screen = useMemo(() => [...(index ?? [])].reverse().find((s) => s.start <= at)?.screen ?? "", [index, at]);
  const view = [...views].reverse().find((s) => s.start <= at);

  const seek = (to: number) => setAt(Math.min(end, Math.max(start, to)));
  const toggle = () => { if (at >= end) setAt(start); setPlaying((p) => !p); };
  const keys = (e: React.KeyboardEvent) => {
    const target = e.target as HTMLElement;
    if (target.closest("input[type=search], input[type=text], select, textarea")) return;
    if (e.key === " " && target.tagName !== "BUTTON") { e.preventDefault(); toggle(); }
    else if (e.key === "s" || e.key === "S") setSkip((v) => !v);
  };
  const full = () => {
    const el = root.current?.querySelector<HTMLElement>(".obs-dd-player-col");
    if (!el) return;
    if (document.fullscreenElement) void document.exitFullscreen();
    else void el.requestFullscreen?.();
  };

  if (error) return <EmptyState kind="no-data" what="The replay could not be read. Try again in a moment." />;
  if (!index) return <Skeleton lines={8} />;
  // The newest listed event at or before the playhead (vitals are not listed).
  const current = timed.reduce((best, e, i) => e.ms <= at && e.kind !== "vitals" ? i : best, -1);
  const control: ReplayControl = { seek: (ms) => { seek(ms); setPlaying(false); }, at, start, end, events: timed };
  const left = (t: number) => `${((t - start) / span) * 100}%`;
  const width = (a: number, b: number) => `${(Math.max(0, b - a) / span) * 100}%`;

  return <div className={`obs-dd-replay${tall ? " is-tall" : ""}`} ref={root} onKeyDown={keys}>
    <div className="obs-dd-player-col">
      <div className="obs-dd-stage" ref={stage}>
        {index.length ? <canvas ref={canvas} className="obs-dd-canvas" aria-label={`Replay of session ${session}${screen ? `, screen ${screen}` : ""}`} role="img" />
          : <p className="obs-dd-stage-empty">No replay for this session: it was not sampled for replay, or the app sent none in this range. Its events are listed beside.</p>}
        {index.length > 0 && !records.length && <p className="obs-dd-stage-empty">Loading the recording…</p>}
      </div>
      {index.length > 0 && <div className="obs-dd-bar">
        <div className="obs-dd-track">
          <div className="obs-dd-dots" aria-hidden="true">
            {timed.map((e, i) => { const tone = e.kind === "crash" || e.kind === "anr" || e.kind === "error" || (e.status ?? 0) >= 400 ? "bad" : e.kind === "action" && e.fields?.frustration ? "warn" : e.kind === "action" || e.kind === "screen" ? "ok" : "";
              return tone ? <span key={i} className={`obs-dd-dot is-${tone}`} style={{ left: left(e.ms) }} /> : null; })}
          </div>
          <div className="obs-dd-rail" aria-hidden="true">
            {idle.map(([a, b]) => <span key={a} className="obs-dd-idle" style={{ left: left(a), width: width(a, b) }} />)}
            {offline.map(([a, b]) => <span key={`off${a}`} className="obs-dd-offline" style={{ left: left(Math.max(start, a)), width: width(Math.max(start, a), Math.min(end, b)) }} />)}
            <span className="obs-dd-played" style={{ width: width(start, at) }} />
            <span className="obs-dd-knob" style={{ left: left(at) }} />
          </div>
          <input className="obs-dd-seek" type="range" aria-label="Replay position" min={start} max={end || start + 1} value={at} onChange={(e) => seek(Number(e.target.value))} />
        </div>
        <div className="obs-dd-controls">
          <button type="button" className="obs-dd-icon" onClick={toggle} disabled={!records.length} aria-label={playing ? "Pause" : "Play"} title={playing ? "Pause (space)" : "Play (space)"}><ControlMark name={playing ? "pause" : "play"} /></button>
          <button type="button" className="obs-dd-icon" onClick={() => seek(at - JUMP)} aria-label="Back 10 seconds" title="Back 10 seconds"><ControlMark name="back10" size={22} /></button>
          <button type="button" className="obs-dd-icon" onClick={() => seek(at + JUMP)} aria-label="Forward 10 seconds" title="Forward 10 seconds"><ControlMark name="forward10" size={22} /></button>
          <span className="obs-dd-time">{clock(at - start)} / {clock(end - start)}</span>
          <select className="obs-dd-select" aria-label="Replay speed" value={speed} onChange={(e) => setSpeed(Number(e.target.value) as (typeof SPEEDS)[number])}>
            {SPEEDS.map((s) => <option key={s} value={s}>{s}x</option>)}
          </select>
          <button type="button" aria-pressed={skip} className={`obs-dd-toggle${skip ? " is-on" : ""}`} onClick={() => setSkip(!skip)} title="Skip inactivity (S)">
            <svg viewBox="0 0 24 24" width="14" height="14" aria-hidden="true" fill="currentColor"><path d="M4 5v14l8-7zM12 5v14l8-7z" /></svg>Skip inactivity
          </button>
          {views.length > 0 && <select className="obs-dd-select is-view" aria-label="Jump to a screen" value={view ? String(view.seq) : ""} onChange={(e) => { const to = views.find((v) => String(v.seq) === e.target.value); if (to) seek(to.start); }}>
            {views.map((v) => <option key={v.seq} value={String(v.seq)}>{v.screen}</option>)}
          </select>}
          <span className="obs-dd-spacer" />
          <button type="button" className="obs-dd-icon" onClick={full} aria-label="Full screen" title="Full screen"><ControlMark name="fullscreen" /></button>
        </div>
      </div>}
    </div>
    <aside className="obs-dd-side" aria-label="Session details">
      {typeof aside === "function" ? aside(control) : aside}
      {offline.length > 0 && !hideEvents && <p className="obs-dd-legend"><span className="obs-dd-legend-off" aria-hidden="true" />Offline for {offline.length === 1 ? "one spell" : `${offline.length} spells`}, shaded amber on the timeline.</p>}
      {!hideEvents && <>
      <label className="obs-dd-search"><ControlMark name="search" size={16} /><span className="obs-sr-only">Search for events by name</span>
        <input type="search" value={find} placeholder="Search for events by name" onChange={(e) => setFind(e.target.value)} /></label>
      <ol className="obs-dd-events" aria-label="Session events">
        {groups.map((g, gi) => <li key={gi} className="obs-dd-group">
          {g.screen && <div className="obs-dd-group-head"><span><EventMark icon="screen" />{g.screen}</span></div>}
          <ol>{g.rows.map((r) => { const open = expanded === r.index; const facts = open ? eventFacts(r.first) : [];
            return <li key={r.index}>
            <button type="button" className={`obs-dd-event is-${r.line.tone}${r.index === current ? " is-current" : ""}`} aria-current={r.index === current ? "true" : undefined} aria-expanded={open}
              onClick={() => { setAt(r.first.ms); setPlaying(false); setExpanded(open ? null : r.index); }}>
              <span className="obs-dd-event-time">{clock(r.first.ms - start)}</span>
              <EventMark icon={r.line.icon} />
              <span className="obs-dd-event-text">{r.line.verb && <>{r.line.verb} </>}<strong>{r.line.subject}</strong></span>
              {r.line.times > 1 && <span className="obs-dd-times">x{r.line.times}</span>}
            </button>
            {open && <div className="obs-dd-facts">
              {facts.length > 0 && <dl>{facts.map(([k, v]) => <div key={k}><dt>{k}</dt><dd>{v}</dd></div>)}</dl>}
              {r.first.stack && <details><summary>Stack trace</summary><pre>{r.first.stack}</pre></details>}
              {r.first.trace_id && onTrace && <button type="button" className="obs-dd-linkbtn" onClick={() => onTrace(r.first.trace_id)}>Open the backend trace <ControlMark name="external" size={14} /></button>}
              {!facts.length && !r.first.stack && <span className="muted">Nothing more was recorded for this event.</span>}
            </div>}
          </li>; })}</ol>
        </li>)}
        {!find && end > start && <li className="obs-dd-group"><ol><li><button type="button" className="obs-dd-event is-end" onClick={() => { setAt(end); setPlaying(false); }}>
          <span className="obs-dd-event-time">{clock(end - start)}</span><EventMark icon="end" /><span className="obs-dd-event-text">End of session</span></button></li></ol></li>}
        {!groups.length && <li className="muted obs-dd-none">{find ? "No event matches this search." : "No events inside the recorded time."}</li>}
      </ol>
      </>}
    </aside>
  </div>;
}
