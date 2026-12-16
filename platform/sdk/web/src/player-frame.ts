import { Replayer } from 'rrweb';
import { preparePlayback, type Playback, type PlaybackChunk, type PlaybackSegment } from './playback.js';
import type { ReplayPlayerState } from './player.js';

let port: MessagePort | undefined;
let playback: Playback | undefined;
let renderer: Replayer | undefined;
let activeGroup: { start: number; end: number } | undefined;
let generation = 0;
let loading = 0;
let state: ReplayPlayerState = { phase: 'empty', positionMs: 0, durationMs: 0, gaps: [] };
const root = document.getElementById('replay')!;
function publish(id?: number, ok = true): void { port?.postMessage({ ...(id === undefined ? {} : { id, ok }), state }); }
function dispose(): void {
  const previous = renderer; renderer = undefined; activeGroup = undefined;
  try { previous?.destroy(); } catch { /* Remove the entire subtree even if third-party cleanup fails. */ }
  root.replaceChildren();
}
function clear(): void {
  generation++; dispose(); playback = undefined;
  state = { phase: 'empty', positionMs: 0, durationMs: 0, gaps: [] };
}
function time(): void {
  if (renderer && activeGroup && playback && state.phase === 'playing') {
    state.positionMs = Math.max(0, Math.min(state.durationMs, renderer.getCurrentTime() + activeGroup.start - playback.start));
  }
}
function seek(position: number, play = false): void {
  if (!playback || !Number.isFinite(position) || position < 0) throw new Error('invalid seek');
  const offset = Math.min(position, state.durationMs), target = playback.start + offset;
  dispose(); state.positionMs = offset;
  if (playback.gaps.some(gap => gap.start <= target && target < gap.end)) { state.phase = 'gap'; return; }
  let index = -1;
  for (let i = 0; i < playback.segments.length; i++) if (playback.segments[i]!.start <= target) index = i;
  if (index < 0) { state.phase = 'gap'; return; }
  while (index > 0 && !playback.segments[index]!.gapBefore) index--;
  const group: PlaybackSegment[] = [playback.segments[index]!];
  for (let i = index + 1; i < playback.segments.length && !playback.segments[i]!.gapBefore; i++) group.push(playback.segments[i]!);
  const start = group[0]!.start, end = group.at(-1)!.end;
  if (target > end) { state.phase = 'gap'; return; }
  const events = group.flatMap(segment => segment.events);
  const local = new Replayer(events as ConstructorParameters<typeof Replayer>[0], {
    root, mouseTail: false, skipInactive: false, showWarning: false, showDebug: false, triggerFocus: false,
    UNSAFE_replayCanvas: false, useVirtualDom: false, logger: { log: () => {}, warn: () => {} },
  });
  renderer = local; activeGroup = { start, end };
  local.on('finish', () => {
    if (renderer !== local || !playback) return;
    state.positionMs = end - playback.start;
    state.phase = end < playback.end ? 'gap' : 'ended';
    publish();
  });
  state.phase = play ? 'playing' : 'paused';
  if (play) local.play(target - start);
  // rrweb applies events strictly before its pause offset; timestamps are integer milliseconds.
  else local.pause(target - start + 1);
}
async function receive(event: MessageEvent): Promise<void> {
  const message = event.data as { id?: unknown; name?: unknown; value?: unknown } | null;
  if (!message || !Number.isSafeInteger(message.id) || (message.id as number) <= 0 || typeof message.name !== 'string') return;
  const id = message.id as number;
  let loadGeneration: number | undefined;
  try {
    switch (message.name) {
      case 'load': {
        if (loading >= 2) throw new Error('load limit');
        clear(); state.phase = 'loading'; publish();
        const version = generation;
        loadGeneration = version;
        loading++;
        let result: Playback;
        try { result = await preparePlayback(message.value as readonly PlaybackChunk[]); }
        finally { loading--; }
        if (generation !== version) { publish(id, false); return; }
        if (result.end - result.start > 604_800_000) throw new Error('playback duration limit');
        playback = result;
        state = { phase: 'paused', positionMs: 0, durationMs: result.end - result.start,
          gaps: result.gaps.map(gap => ({ ...gap, start: gap.start - result.start, end: gap.end - result.start })) };
        seek(0); break;
      }
      case 'seek':
        if (typeof message.value !== 'number') throw new Error('invalid position');
        seek(message.value); break;
      case 'play': seek(state.positionMs, true); break;
      case 'pause': time(); renderer?.pause(); if (state.phase === 'playing') state.phase = 'paused'; break;
      case 'reset': clear(); break;
      default: throw new Error('unknown command');
    }
    publish(id);
  } catch {
    if (loadGeneration !== undefined && generation !== loadGeneration) { publish(id, false); return; }
    clear(); state.phase = 'error'; publish(id, false);
  }
}
window.addEventListener('message', event => {
  if (port || window.parent === window || event.source !== window.parent || event.origin === 'null'
    || event.data?.type !== 'artemis-replay-init' || event.data?.version !== 1 || event.ports.length !== 1) return;
  port = event.ports[0]!;
  port.onmessage = event => { void receive(event); };
  port.postMessage({ ready: 1 });
});
const timer = setInterval(() => { if (state.phase === 'playing') { time(); publish(); } }, 250);
window.addEventListener('pagehide', () => { clearInterval(timer); clear(); port?.close(); }, { once: true });
