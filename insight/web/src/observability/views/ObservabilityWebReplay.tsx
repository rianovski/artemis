import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { Maximize, Minimize, Pause, Play, RotateCcw } from "lucide-react";
import type { ObservabilityApi, ObsWebReplaySegment, ObsWorkspace } from "../api/observability.ts";
import { fitFrame, loadPlan, missingSeqs, playClock, replayEvents, replayMarks, seekOffset, viewportOf, type WebReplayEvent, type WebReplaySegmentData } from "../domain/webReplay.ts";

// A browser session's replay (rrweb, recorded by the generic-service chart's
// script next to Faro): the page as the visitor saw it, form values masked in
// their browser. rrweb-player only draws the page; play, seek, speed and the
// scrubber with its click/page/error marks are ours, so the controls fit the
// panel and the activity list can follow the playhead.

/** Segments per request (the API's cap) and at most this many (~30 min) per session. */
const BATCH = 6;
const MAX_SEGMENTS = 180;
const SPEEDS = [1, 2, 4, 8];
/** Data requests in flight at once after the first. */
const PARALLEL = 3;
// The player's code, fetched while the recording's list is read.
const loadPlayer = () => Promise.all([import("rrweb-player"), import("rrweb-player/dist/style.css")]);

interface ReplayerLike {
  play: (offset?: number) => void;
  pause: (offset?: number) => void;
  getCurrentTime: () => number;
  setConfig: (config: { speed?: number; skipInactive?: boolean }) => void;
  on: (event: string, handler: () => void) => void;
}
interface PlayerLike {
  $destroy: () => void;
  addEvent: (event: never) => void;
  $set: (props: { width: number; height: number }) => void;
  triggerResize: () => void;
  getReplayer: () => ReplayerLike;
  getMetaData: () => { totalTime: number; startTime: number };
}

/** Where the replay is: absolute time (ms since the epoch) and whether it plays. */
export interface ReplayClock { at: number; playing: boolean }

export function WebReplay({ api, workspace, range, session, where, seekTo, errorTimes, onRecorded, onClock }: {
  api: ObservabilityApi; workspace: ObsWorkspace; range: string; session: string;
  /** The session's first and last activity (ms since the epoch): the API then reads only that stretch. */
  where?: { since: number; until: number };
  seekTo?: { t: number; n: number }; errorTimes?: number[];
  onRecorded?: (recorded: boolean) => void; onClock?: (clock: ReplayClock) => void;
}) {
  const [index, setIndex] = useState<ObsWebReplaySegment[] | null>(null);
  const [data, setData] = useState<WebReplaySegmentData[]>([]);
  const [done, setDone] = useState(false);
  const [error, setError] = useState("");
  const [gaps, setGaps] = useState(0);
  const [ready, setReady] = useState(false);
  const [at, setAt] = useState(0);
  const [playing, setPlaying] = useState(false);
  const [speed, setSpeed] = useState(1);
  const [skip, setSkip] = useState(true);
  const [full, setFull] = useState(false);
  const shell = useRef<HTMLElement>(null);
  const stage = useRef<HTMLDivElement>(null);
  const host = useRef<HTMLDivElement>(null);
  const player = useRef<PlayerLike | null>(null);
  // A seek asked for before the player was built is applied once it is.
  const wanted = useRef(seekTo);
  wanted.current = seekTo;
  const clockOut = useRef(onClock);
  clockOut.current = onClock;

  const since = where?.since, until = where?.until;
  useEffect(() => {
    let live = true;
    setIndex(null); setData([]); setDone(false); setError(""); setGaps(0); setReady(false); setAt(0); setPlaying(false);
    const hint = since !== undefined && until !== undefined ? { since, until } : undefined;
    (async () => {
      try {
        const [list] = await Promise.all([api.webReplay(workspace.cluster, workspace.project, range, session, hint), loadPlayer().catch(() => undefined)]);
        if (!live) return;
        const segments = list.segments.slice(0, MAX_SEGMENTS);
        setIndex(segments);
        onRecorded?.(segments.length > 0);
        const plan = loadPlan(segments, BATCH);
        // Parts come back in any order and reach the player in seq order: rrweb
        // plays forward, so a later part waits for the ones before it.
        const parts: Array<WebReplaySegmentData[] | undefined> = [];
        let flushed = 0;
        const flush = () => {
          const out: WebReplaySegmentData[] = [];
          while (flushed < plan.length && parts[flushed]) out.push(...parts[flushed++]!);
          if (out.length) setData((prev) => [...prev, ...out]);
          if (flushed === plan.length) setDone(true);
        };
        const load = async (i: number) => {
          const p = plan[i];
          try {
            const part = await api.webReplayData(workspace.cluster, workspace.project, range, session, p.from, p.to, { since: p.since, until: p.until });
            if (!live) return;
            parts[i] = part.segments.flatMap((s) => (s.data ? [{ seq: s.seq, start: s.start, end: s.end, events: s.data.events as WebReplayEvent[] }] : []));
          } catch (e) {
            if (!live) return;
            if (i === 0) throw e;
            parts[i] = [];
            setGaps((n) => n + 1);
          }
          flush();
        };
        if (!plan.length) { setDone(true); return; }
        // The first part alone, so the page draws as soon as it can.
        await load(0);
        let next = 0;
        await Promise.all(Array.from({ length: PARALLEL }, async () => {
          for (let i = ++next; i < plan.length && live; i = ++next) await load(i);
        }));
      } catch (e) {
        if (live) setError(e instanceof Error ? e.message : "The replay could not be read.");
      }
    })();
    return () => { live = false; };
  }, [api, workspace.cluster, workspace.project, range, session, since, until]);

  // The player starts at the first full snapshot and takes later events as
  // they arrive (rrweb cannot take events before the snapshot it drew).
  // Parts the intake never stored: the replay skips from each to the next page load.
  const missing = useMemo(() => missingSeqs((index ?? []).map((s) => s.seq)), [index]);
  const events = useMemo(() => replayEvents(data, missing), [data, missing]);
  const latest = useRef(events);
  latest.current = events;
  const applied = useRef(0);
  const canBuild = events.length >= 2;
  const start = events[0]?.timestamp ?? 0;
  const total = events.length > 1 ? events[events.length - 1].timestamp - start : 0;
  const viewport = useMemo(() => viewportOf(events), [events]);
  const marks = useMemo(() => replayMarks(events, errorTimes, total / 200), [events, errorTimes, total]);

  const frame = useCallback(() => {
    // The shell's width, not the stage's: the stage holds the player, so
    // measuring it would keep a full-screen-sized frame after leaving full screen.
    const box = shell.current;
    if (!box) return { width: 640, height: 400 };
    const inFull = document.fullscreenElement === box;
    const maxHeight = inFull ? window.innerHeight - 72 : Math.min(window.innerHeight * 0.62, 620);
    return fitFrame(box.clientWidth, maxHeight, viewport);
  }, [viewport]);

  useEffect(() => {
    const target = host.current;
    if (!target || !canBuild) return;
    let live = true;
    let built: PlayerLike | null = null;
    (async () => {
      const [{ default: Player }] = await loadPlayer();
      if (!live) return;
      target.replaceChildren();
      const first = latest.current;
      applied.current = first.length;
      built = new Player({
        target,
        props: { events: first as never, ...frame(), autoPlay: false, skipInactive: true, showController: false, mouseTail: false, speed: 1 },
      }) as unknown as PlayerLike;
      player.current = built;
      built.getReplayer().on("finish", () => setPlaying(false));
      setSpeed(1); setSkip(true); setPlaying(false);
      const offset = wanted.current ? seekOffset(first, wanted.current.t) : null;
      built.getReplayer().pause(offset ?? 0);
      setAt(offset ?? 0);
      setReady(true);
    })().catch((e) => { if (live) setError(e instanceof Error ? e.message : "The player could not start."); });
    return () => { live = false; built?.$destroy(); player.current = null; applied.current = 0; setReady(false); };
  }, [canBuild, frame]);

  // Events that arrived after the player was built.
  useEffect(() => {
    const p = player.current;
    if (!ready || !p || events.length <= applied.current) return;
    for (const event of events.slice(applied.current)) p.addEvent(event as never);
    applied.current = events.length;
  }, [events, ready]);

  // The frame follows the panel's width and fullscreen.
  useEffect(() => {
    const box = stage.current;
    if (!box || !ready) return;
    const fit = () => { const p = player.current; if (!p) return; p.$set(frame()); p.triggerResize(); };
    const watch = new ResizeObserver(fit);
    watch.observe(shell.current ?? box);
    const onFull = () => { setFull(document.fullscreenElement === shell.current); requestAnimationFrame(fit); };
    document.addEventListener("fullscreenchange", onFull);
    return () => { watch.disconnect(); document.removeEventListener("fullscreenchange", onFull); };
  }, [ready, frame]);

  // The playhead, read from rrweb while it plays (rrweb has no tick event).
  useEffect(() => {
    if (!playing || !ready) return;
    let raf = 0, last = 0;
    const tick = (now: number) => {
      if (now - last > 200) {
        last = now;
        const offset = Math.min(total, player.current?.getReplayer().getCurrentTime() ?? 0);
        setAt(offset);
      }
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [playing, ready, total]);

  useEffect(() => { if (ready) clockOut.current?.({ at: start + at, playing }); }, [ready, start, at, playing]);

  const seek = useCallback((offset: number, play?: boolean) => {
    const replayer = player.current?.getReplayer();
    if (!replayer) return;
    const to = Math.min(Math.max(0, offset), total);
    const go = play ?? playing;
    if (go) replayer.play(to); else replayer.pause(to);
    setPlaying(go);
    setAt(to);
  }, [playing, total]);

  // A timeline row asks for its moment.
  useEffect(() => {
    if (!seekTo || !ready) return;
    const offset = seekOffset(events, seekTo.t);
    if (offset !== null) seek(offset);
  }, [seekTo]); // eslint-disable-line react-hooks/exhaustive-deps

  const toggle = () => {
    if (!ready) return;
    if (playing) { player.current?.getReplayer().pause(); setPlaying(false); return; }
    seek(at >= total - 50 ? 0 : at, true);
  };
  const changeSpeed = (value: number) => { setSpeed(value); player.current?.getReplayer().setConfig({ speed: value }); };
  const changeSkip = (value: boolean) => { setSkip(value); player.current?.getReplayer().setConfig({ skipInactive: value }); };
  const toggleFull = () => {
    if (document.fullscreenElement) void document.exitFullscreen();
    else void shell.current?.requestFullscreen?.();
  };
  const keys = (event: KeyboardEvent) => {
    const target = event.target as HTMLElement;
    if (target.closest("input[type=range], select")) return;
    if (event.key === " " || event.key === "k") { event.preventDefault(); toggle(); }
    else if (event.key === "ArrowLeft") { event.preventDefault(); seek(at - 5000); }
    else if (event.key === "ArrowRight") { event.preventDefault(); seek(at + 5000); }
    else if (event.key === "f") { event.preventDefault(); toggleFull(); }
  };

  if (error) return <p className="notice error" role="alert">{error}</p>;
  if (index === null) return <section className="obs-wr is-loading" aria-label="Session replay" aria-busy="true"><div className="obs-wr-stage obs-wr-placeholder"><span className="muted">Looking for a recording…</span></div></section>;
  if (!index.length) return null;
  const pages = [...new Set(index.map((s) => s.screen).filter(Boolean))];
  const clicks = index.reduce((n, s) => n + s.touches, 0);
  const progress = total ? (at / total) * 100 : 0;
  const cannotDraw = done && events.length < 2;
  // No listed segment holds a full snapshot: the page itself never arrived, so no range shows it.
  const noSnapshot = !index.some((s) => s.full);
  return <section ref={shell} className={`obs-wr${full ? " is-full" : ""}`} aria-label="Session replay" onKeyDown={keys}>
    <div ref={stage} className="obs-wr-stage">
      <div ref={host} className="obs-wr-host" />
      {!done && !ready && <div className="obs-wr-placeholder" role="status">
        <span>Loading the recording</span>
        <span className="obs-wr-loadbar" aria-hidden="true"><span style={{ width: `${(data.length / Math.max(1, index.length)) * 100}%` }} /></span>
        <small className="muted">{data.length} of {index.length} segments</small>
      </div>}
      {!done && ready && <span className="obs-wr-loading" role="status">Loading {data.length} of {index.length}</span>}
      {cannotDraw && <div className="obs-wr-placeholder"><span className="muted">{noSnapshot
        ? "The page this recording starts from never reached Artemis Insight (the visitor left within seconds of loading it, or it was too large to send), so it cannot be drawn. The activity on the right is complete."
        : "The recording in this range starts after its page loaded, so it cannot be drawn. Widen the time range."}</span></div>}
      {ready && !playing && <button type="button" className="obs-wr-bigplay" onClick={toggle} aria-label={at >= total - 50 ? "Play again" : "Play"}>{at >= total - 50 ? <RotateCcw size={22} /> : <Play size={24} />}</button>}
    </div>
    <div className="obs-wr-bar">
      <button type="button" className="obs-wr-play" onClick={toggle} disabled={!ready} aria-label={playing ? "Pause" : "Play"} title={playing ? "Pause (space)" : "Play (space)"}>{playing ? <Pause size={16} /> : <Play size={16} />}</button>
      <span className="obs-wr-time"><strong>{playClock(at)}</strong><span className="muted"> / {playClock(total)}</span></span>
      <div className="obs-wr-track">
        <div className="obs-wr-rail" aria-hidden="true">
          <span className="obs-wr-fill" style={{ width: `${progress}%` }} />
          {total > 0 && marks.map((mark, i) => <span key={i} className={`obs-wr-mark is-${mark.kind}`} style={{ left: `${(mark.offset / total) * 100}%` }} />)}
        </div>
        <input type="range" min={0} max={Math.max(1, total)} step={100} value={at} disabled={!ready} aria-label="Replay position" aria-valuetext={`${playClock(at)} of ${playClock(total)}`} onChange={(e) => seek(Number(e.currentTarget.value))} />
      </div>
      <div className="obs-wr-tools">
        <div className="obs-wr-speed" role="group" aria-label="Speed">{SPEEDS.map((s) => <button key={s} type="button" aria-pressed={speed === s} disabled={!ready} onClick={() => changeSpeed(s)}>{s}×</button>)}</div>
        <label className="obs-wr-skip" title="Jump over stretches where nothing happens"><input type="checkbox" checked={skip} disabled={!ready} onChange={(e) => changeSkip(e.currentTarget.checked)} /> Skip idle</label>
        <button type="button" className="obs-wr-icon" onClick={toggleFull} disabled={!ready} aria-label={full ? "Exit full screen" : "Full screen"} title={full ? "Exit full screen (f)" : "Full screen (f)"}>{full ? <Minimize size={18} /> : <Maximize size={18} />}</button>
      </div>
    </div>
    <p className="obs-wr-facts muted">
      <span>{index.length} segment{index.length === 1 ? "" : "s"}</span>
      {pages.length > 0 && <span>{pages.length} page{pages.length === 1 ? "" : "s"}</span>}
      <span>{clicks} click{clicks === 1 ? "" : "s"}</span>
      {ready && <span title="The visitor's browser window; the replay keeps its shape">Window {viewport.width}×{viewport.height}</span>}
      <span>Form values masked in the visitor's browser</span>
      <span className="obs-wr-legend" aria-hidden="true"><i className="is-click" />click <i className="is-page" />page load <i className="is-error" />error</span>
      {gaps > 0 && <span>{gaps} part{gaps === 1 ? "" : "s"} of the recording could not be read and {gaps === 1 ? "is" : "are"} skipped</span>}
      {missing.size > 0 && <span>{missing.size} part{missing.size === 1 ? "" : "s"} never arrived from the visitor's browser; the replay jumps over {missing.size === 1 ? "it" : "them"} to the next page load</span>}
      {index.length >= MAX_SEGMENTS && <span>Only the first {MAX_SEGMENTS} segments (about 30 minutes) are played</span>}
    </p>
  </section>;
}
