import type { PlaybackChunk, PlaybackGap } from './playback.js';
export type { PlaybackChunk } from './playback.js';
export interface ReplayPlayerState {
  phase: 'empty' | 'loading' | 'paused' | 'playing' | 'gap' | 'ended' | 'error';
  positionMs: number;
  durationMs: number;
  gaps: PlaybackGap[];
}
export interface ReplayPlayerOptions {
  /** Serve the generated player frame on a dedicated origin, separate from the investigator UI. */
  frameUrl: string;
  /** Bounded to 100..60,000 ms; a timeout destroys the frame and its retained data. */
  commandTimeoutMs?: number;
  onState?: (state: Readonly<ReplayPlayerState>) => void;
}
export interface ReplayPlayer {
  load(chunks: readonly PlaybackChunk[]): Promise<Readonly<ReplayPlayerState>>;
  seek(positionMs: number): Promise<Readonly<ReplayPlayerState>>;
  play(): Promise<Readonly<ReplayPlayerState>>;
  pause(): Promise<Readonly<ReplayPlayerState>>;
  reset(): Promise<Readonly<ReplayPlayerState>>;
  destroy(): void;
  getState(): Readonly<ReplayPlayerState>;
}
type Pending = { resolve: (state: ReplayPlayerState) => void; reject: (reason: Error) => void; timer: ReturnType<typeof setTimeout> };
const phases = new Set(['empty', 'loading', 'paused', 'playing', 'gap', 'ended', 'error']);
const reasons = new Set(['missing_chunk', 'queue_limit', 'background', 'capture_restart']);
const finite = (n: unknown): n is number => typeof n === 'number' && Number.isFinite(n) && n >= 0 && n <= 604_800_000;
function validState(value: unknown): value is ReplayPlayerState {
  if (!value || typeof value !== 'object') return false;
  const state = value as ReplayPlayerState;
  return phases.has(state.phase) && finite(state.positionMs) && finite(state.durationMs) && state.positionMs <= state.durationMs
    && Array.isArray(state.gaps) && state.gaps.length <= 32 && state.gaps.every(gap => finite(gap.start) && finite(gap.end) && gap.end >= gap.start && gap.end <= state.durationMs && reasons.has(gap.reason));
}

/** The parent retains authorization; only already-authorized chunk bodies cross the private MessagePort. */
export async function createReplayPlayer(container: HTMLElement, options: ReplayPlayerOptions): Promise<ReplayPlayer> {
  const url = new URL(options.frameUrl);
  if (!['https:', 'http:'].includes(url.protocol) || url.username || url.password || url.search || url.hash
    || url.origin === location.origin || (url.protocol === 'http:' && !['localhost', '127.0.0.1', '[::1]'].includes(url.hostname))) {
    throw new TypeError('player frame requires a separate HTTPS origin; HTTP loopback is allowed for fixtures');
  }
  if (!container.isConnected) throw new TypeError('player container must be connected');
  const timeoutMs = typeof options.commandTimeoutMs === 'number' && Number.isFinite(options.commandTimeoutMs)
    ? Math.max(100, Math.min(60_000, Math.floor(options.commandTimeoutMs))) : 10_000;
  const iframe = document.createElement('iframe');
  iframe.title = 'Session replay';
  iframe.setAttribute('sandbox', 'allow-scripts allow-same-origin');
  iframe.setAttribute('allow', "camera 'none'; microphone 'none'; geolocation 'none'; clipboard-read 'none'; clipboard-write 'none'");
  iframe.referrerPolicy = 'no-referrer';
  iframe.tabIndex = -1;
  iframe.style.cssText = 'width:100%;height:100%;border:0';
  iframe.hidden = true;
  const channel = new MessageChannel();
  const pending = new Map<number, Pending>();
  let destroyed = false;
  let sequence = 0;
  let state: ReplayPlayerState = { phase: 'empty', positionMs: 0, durationMs: 0, gaps: [] };
  const snapshot = () => ({ ...state, gaps: state.gaps.map(gap => ({ ...gap })) });
  function update(value: ReplayPlayerState): void {
    state = { phase: value.phase, positionMs: value.positionMs, durationMs: value.durationMs, gaps: value.gaps.map(gap => ({ ...gap })) };
    try { options.onState?.(snapshot()); } catch { /* A host callback cannot break channel cleanup. */ }
  }
  let readyResolve: () => void, readyReject: (error: Error) => void;
  const ready = new Promise<void>((resolve, reject) => { readyResolve = resolve; readyReject = reject; });
  const deadline = setTimeout(() => readyReject(new Error('player frame readiness deadline exceeded')), 10_000);
  channel.port1.onmessage = event => {
    if (destroyed || !event.data || typeof event.data !== 'object') return;
    const message = event.data as { ready?: unknown; state?: unknown; id?: unknown; ok?: unknown };
    if (message.ready === 1) { readyResolve(); return; }
    if (!validState(message.state)) return;
    if (typeof message.id !== 'number') { update(message.state); return; }
    const work = pending.get(message.id);
    if (!work) return;
    update(message.state);
    clearTimeout(work.timer); pending.delete(message.id);
    if (message.ok === true) work.resolve(snapshot());
    else work.reject(new Error('replay command rejected'));
  };
  const loaded = () => iframe.contentWindow?.postMessage({ type: 'artemis-replay-init', version: 1 }, url.origin, [channel.port2]);
  iframe.addEventListener('load', loaded, { once: true });
  function destroy(reason = new Error('player destroyed')): void {
    if (destroyed) return;
    destroyed = true; clearTimeout(deadline);
    iframe.removeEventListener('load', loaded);
    iframe.remove(); channel.port1.close(); channel.port2.close();
    for (const work of pending.values()) { clearTimeout(work.timer); work.reject(reason); }
    pending.clear(); state = { phase: 'empty', positionMs: 0, durationMs: 0, gaps: [] };
  }
  iframe.src = url.href;
  container.append(iframe);
  try { await ready; } catch (error) { destroy(); throw error; } finally { clearTimeout(deadline); }
  function command(name: string, value?: unknown): Promise<ReplayPlayerState> {
    if (destroyed || !iframe.isConnected) return Promise.reject(new Error('player destroyed'));
    if (pending.size >= 16) return Promise.reject(new Error('player command limit'));
    const id = ++sequence;
    return new Promise<ReplayPlayerState>((resolve, reject) => {
      const timer = setTimeout(() => { destroy(new Error('player command deadline exceeded')); }, timeoutMs);
      pending.set(id, { resolve, reject, timer });
      try { channel.port1.postMessage({ id, name, value }); }
      catch { clearTimeout(timer); pending.delete(id); reject(new Error('player command serialization failed')); }
    });
  }
  let loadVersion = 0;
  return {
    async load(chunks) {
      const version = ++loadVersion;
      iframe.hidden = true;
      // Reset is sent before preflight, so even an invalid replacement retires the previous recording.
      const reset = command('reset');
      let validationError: Error | undefined;
      let bytes = 0;
      try {
        if (!Array.isArray(chunks) || !chunks.length || chunks.length > 32) throw new TypeError('playback requires 1..32 chunks');
        for (const item of chunks) {
          if (!item || typeof item.body !== 'string' || item.body.length > 1_048_576) throw new TypeError('playback chunk limit');
          bytes += new TextEncoder().encode(item.body).byteLength;
        }
        if (bytes > 8 * 1024 * 1024) throw new TypeError('playback byte limit');
      } catch { validationError = new TypeError('invalid playback window'); }
      await reset;
      if (validationError) throw validationError;
      if (version !== loadVersion) throw new Error('playback load superseded');
      const result = await command('load', chunks);
      if (version === loadVersion && !destroyed) iframe.hidden = false;
      return result;
    },
    seek(positionMs) {
      if (!finite(positionMs)) return Promise.reject(new TypeError('invalid replay position'));
      return command('seek', positionMs);
    },
    play: () => command('play'),
    pause: () => command('pause'),
    async reset() {
      loadVersion++; iframe.hidden = true;
      return command('reset');
    },
    destroy,
    getState: snapshot,
  };
}
