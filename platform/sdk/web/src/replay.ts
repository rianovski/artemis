import { record } from 'rrweb';
import { sanitizeReplayEvent, type ReplayEvent } from './replay-privacy.js';

export interface ReplayOptions {
  /** Conservative DOM capture; text and inputs are always masked. */
  enabled: boolean;
  maxQueueBytes?: number;
  maxChunkBytes?: number;
  checkpointIntervalMs?: number;
}
export interface ReplayStats { active: boolean; queuedBytes: number; queuedEvents: number; sent: number; dropped: number; gaps: number; reason: string | null }
export interface ReplayDriver { flush(): Promise<void>; stop(): void; stats(): Readonly<ReplayStats> }
export interface ReplayHost {
  live(): boolean;
  send(body: string): Promise<boolean>;
  ready(): void;
  maxAgeMs: number;
  expired(): void;
}
interface Chunk { body: string; bytes: number; count: number; queuedAt: number }
// rrweb owns a module-global mirror. A second owner must not corrupt the first recording.
let owner: object | undefined;
const encode = new TextEncoder();
const bounded = (value: number | undefined, fallback: number, min: number, max: number) => value !== undefined && Number.isFinite(value) ? Math.min(max, Math.max(min, Math.floor(value))) : fallback;
const id = () => Array.from(crypto.getRandomValues(new Uint8Array(16)), n => n.toString(16).padStart(2, '0')).join('');

export function startReplay(options: ReplayOptions, host: ReplayHost): ReplayDriver {
  const token = {};
  const chunkLimit = bounded(options.maxChunkBytes, 240 * 1024, 4096, 240 * 1024);
  const queueLimit = bounded(options.maxQueueBytes, 1024 * 1024, chunkLimit, 4 * 1024 * 1024);
  const checkpointMs = bounded(options.checkpointIntervalMs, 30_000, 5000, 120_000);
  const stream = id();
  let sequence = 0;
  let checkpoint = 0;
  let events: ReplayEvent[] = [];
  let eventBytes = 0;
  let eventsSince: number | undefined;
  let isCheckpoint = false;
  let gap: 'queue_limit' | 'background' | null = null;
  let pendingMeta: ReplayEvent | undefined;
  let chunks: Chunk[] = [];
  let queuedBytes = 0;
  let stopRecord: (() => void) | undefined;
  let restart: 'queue_limit' | 'background' | undefined;
  let stopped = false;
  let flushing: Promise<void> | undefined;
  let checkpointTimer: ReturnType<typeof setInterval> | undefined;
  let ageTimer: ReturnType<typeof setTimeout> | undefined;
  const stats: ReplayStats = { active: false, queuedBytes: 0, queuedEvents: 0, sent: 0, dropped: 0, gaps: 0, reason: null };
  const current = () => !stopped && host.live();
  function halt(reason: string): void {
    stats.active = false; stats.reason = reason;
    const dispose = stopRecord; stopRecord = undefined;
    clearInterval(checkpointTimer); checkpointTimer = undefined;
    try { dispose?.(); } catch { /* Purge and consent fencing must finish even if a host hook throws. */ }
  }
  function expired(): boolean {
    const oldest = chunks[0]?.queuedAt ?? eventsSince;
    if (oldest === undefined || performance.now() - oldest < host.maxAgeMs) return false;
    host.expired();
    return true;
  }
  function scheduleAge(): void {
    clearTimeout(ageTimer); ageTimer = undefined;
    const oldest = chunks[0]?.queuedAt ?? eventsSince;
    if (oldest !== undefined && current()) ageTimer = setTimeout(() => { if (!expired()) scheduleAge(); }, Math.max(1, host.maxAgeMs - (performance.now() - oldest)));
  }
  function seal(): void {
    if (!events.length) return;
    const body = JSON.stringify({ schema_version: 1, codec: 'rrweb@2.2.2', privacy_policy_version: 1,
      stream_id: stream, epoch: 0, batch_id: id(), first_sequence: sequence, checkpoint: isCheckpoint,
      checkpoint_sequence: checkpoint, gap_reason: isCheckpoint ? gap : null, events });
    const bytes = encode.encode(body).byteLength;
    chunks.push({ body, bytes, count: events.length, queuedAt: eventsSince ?? performance.now() }); queuedBytes += bytes; sequence += events.length;
    events = []; eventBytes = 0; eventsSince = undefined; isCheckpoint = false; gap = null;
  }
  function overflow(): void {
    stats.dropped++;
    halt('queue_limit');
    restart = 'queue_limit';
    seal();
    host.ready();
  }
  function emit(raw: unknown): void {
    if (!current() || restart || !stats.active || expired()) return;
    let event: ReplayEvent | undefined;
    try { event = sanitizeReplayEvent(raw, id => record.mirror.getNode(id)); }
    catch { stats.dropped++; halt('snapshot_limit'); return; }
    if (!event) return;
    if (event.type === 4) { pendingMeta = event; return; }
    const bytes = encode.encode(JSON.stringify(event)).byteLength;
    if (bytes + 2048 > Math.min(chunkLimit, queueLimit)) { stats.dropped++; halt('snapshot_limit'); return; }
    if (event.type === 2) {
      seal();
      if (queuedBytes + bytes + 2048 > queueLimit) { overflow(); return; }
      checkpoint = sequence;
      isCheckpoint = true;
      if (checkpointTimer === undefined) checkpointTimer = setInterval(() => {
        if (current() && stats.active) {
          try { record.takeFullSnapshot(true); } catch { halt('recorder_error'); }
        }
      }, checkpointMs);
      if (pendingMeta) { events.push(pendingMeta); eventBytes += encode.encode(JSON.stringify(pendingMeta)).byteLength + 1; pendingMeta = undefined; }
    } else if (!events.length && sequence === 0) return;
    if (events.length >= 128 || eventBytes + bytes + 1024 > chunkLimit) seal();
    if (queuedBytes + eventBytes + bytes + 2048 > queueLimit) { overflow(); return; }
    events.push(event); eventBytes += bytes + 1;
    eventsSince ??= performance.now();
    scheduleAge();
    host.ready();
  }
  function begin(): void {
    if (!current()) return;
    if (document.visibilityState === 'hidden') { restart = 'background'; stats.reason = 'background'; return; }
    if (owner && owner !== token) { stats.reason = 'recorder_in_use'; return; }
    owner = token;
    if (restart) { if (sequence > 0) { sequence++; gap = restart; stats.gaps++; } restart = undefined; }
    stats.active = true; stats.reason = null;
    // Snapshot serialization invokes emit synchronously, before record returns its disposer.
    let dispose: (() => void) | undefined;
    try { dispose = record({ emit, maskAllInputs: true, maskTextSelector: '*', maskTextFn: text => text.replace(/\S/g, '*'), maskInputFn: () => '***',
      blockSelector: '[data-artemis-private],.artemis-private,iframe,canvas,img,video,audio,object,embed,svg',
      inlineStylesheet: false, inlineImages: false, collectFonts: false, recordCanvas: false, recordCrossOriginIframes: false,
      keepIframeSrcFn: () => false, slimDOMOptions: 'all',
      sampling: { mousemove: 100, mousemoveCallback: 500, scroll: 150, input: 'last' }, errorHandler: () => { halt('recorder_error'); return true; },
    }); } catch { halt('recorder_error'); }
    if (!dispose || !stats.active || !current()) {
      if (!dispose) halt('recorder_unavailable');
      try { dispose?.(); } catch { /* Remaining teardown is still required. */ }
      detach();
      if (owner === token) owner = undefined;
      return;
    }
    stopRecord = dispose;
  }
  const hide = () => {
    if (!current()) return;
    if (document.visibilityState === 'hidden') { halt('background'); seal(); restart = 'background'; host.ready(); }
    else if (restart && !chunks.length) begin();
  };
  const pageHide = () => { if (current()) { halt('background'); seal(); restart = 'background'; host.ready(); } };
  const pageShow = () => { if (current() && restart && !chunks.length) begin(); };
  function detach(): void {
    document.removeEventListener('visibilitychange', hide);
    window.removeEventListener('pagehide', pageHide); window.removeEventListener('pageshow', pageShow);
  }
  document.addEventListener('visibilitychange', hide);
  window.addEventListener('pagehide', pageHide);
  window.addEventListener('pageshow', pageShow);
  if (typeof document !== 'undefined' && current()) begin();
  return {
    flush() {
      if (flushing) return flushing;
      if (!current() || expired()) return Promise.resolve();
      seal();
      flushing = (async () => {
        while (current() && chunks.length) {
          const chunk = chunks[0]!;
          if (!await host.send(chunk.body) || !current()) break;
          chunks.shift(); queuedBytes -= chunk.bytes; stats.sent += chunk.count;
          scheduleAge();
        }
        if (current() && restart && !chunks.length && document.visibilityState !== 'hidden') begin();
      })().finally(() => { flushing = undefined; });
      return flushing;
    },
    stop() {
      stopped = true; halt('stopped');
      clearTimeout(ageTimer); ageTimer = undefined;
      stats.dropped += chunks.reduce((n, chunk) => n + chunk.count, events.length);
      chunks = []; events = []; queuedBytes = 0; eventBytes = 0; eventsSince = undefined; pendingMeta = undefined;
      detach();
      if (owner === token) owner = undefined;
    },
    stats: () => ({ ...stats, queuedBytes: queuedBytes + eventBytes, queuedEvents: chunks.reduce((n, chunk) => n + chunk.count, events.length) }),
  };
}
