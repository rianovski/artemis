import type { ReplayDriver, ReplayOptions, ReplayStats } from './replay.js';
import { createErrorFrameCapture, type ErrorFrame, type SymbolArtifact } from './symbols.js';
export type { ErrorFrame, SymbolArtifact } from './symbols.js';
export type { ReplayOptions, ReplayStats } from './replay.js';
export type EventKind = 'view' | 'action' | 'error' | 'network' | 'vital' | 'lifecycle' | 'custom';
export type Attribute = string | number | boolean;
export interface Consent { rum: boolean; replay: boolean }
export interface RumEvent {
  id: string;
  kind: EventKind;
  wall_time_ms: number;
  monotonic_ms: number;
  name: string;
  attributes: Record<string, Attribute>;
  error_frames?: ErrorFrame[];
  trace_id: string | null;
  span_id: string | null;
}
export interface RumOptions {
  endpoint: string;
  projectKey: string;
  application: string;
  release: string;
  buildId: string;
  /** Only explicitly approved flat attributes are captured. Sensitive keys remain denied. */
  allowedAttributes?: readonly string[];
  /** Optional application-owned sanitizer. Raw Error details are otherwise omitted. */
  sanitizeError?: (error: Error) => { name: string; attributes?: Record<string, unknown> };
  /** Static exact generated asset bindings; stack text is never queued or transmitted. */
  symbolArtifacts?: readonly SymbolArtifact[];
  instrumentation?: { navigation?: boolean; errors?: boolean; performance?: boolean; network?: boolean; routeName?: () => string };
  /** Exact HTTPS origins allowed to receive traceparent on fetch requests with redirect:error/manual. */
  traceOrigins?: readonly string[];
  /** Recorder is lazy-loaded only after separate replay consent. */
  replay?: ReplayOptions;
  maxQueueItems?: number;
  maxQueueBytes?: number;
  maxBatchItems?: number;
  maxBatchBytes?: number;
  /** Set to zero for explicit flush only. Default: 5 seconds while data is queued. */
  flushIntervalMs?: number;
  maxEventAgeMs?: number;
  maxRetries?: number;
  retryDelayMs?: number;
  requestTimeoutMs?: number;
  transport?: typeof fetch;
  clock?: { wall: () => number; monotonic: () => number };
}
export interface RumStats {
  /** Automatic capture waits for explicit capture/grant after stream retirement. */
  capturePaused: boolean;
  queuedItems: number;
  queuedBytes: number;
  dropped: number;
  sent: number;
  retries: number;
  failures: number;
}
export interface RumClient {
  setConsent(consent: Consent): void;
  /** Retire local account context while retaining the current consent decision. */
  resetAccount(): void;
  startView(name: string): void;
  addAction(name: string, attributes?: Record<string, unknown>): void;
  captureError(error: Error): void;
  addEvent(kind: EventKind, name: string, attributes?: Record<string, unknown>): void;
  flush(): Promise<void>;
  stop(): void;
  destroy(): void;
  getStats(): Readonly<RumStats>;
  getReplayStats(): Readonly<ReplayStats>;
}
interface Entry { event: RumEvent; bytes: number; queuedAt: number }
interface Session { session_id: string; ingest_token: string; expires_at_ms: number }
interface Pending { body: string; batchId: string; first: number; count: number }
const kinds = new Set<EventKind>(['view', 'action', 'error', 'network', 'vital', 'lifecycle', 'custom']);
const sensitive = /password|passwd|secret|token|authorization|cookie|credential|email|phone|address|user.?id|session|body|header|stack|message|url|query/i;
const encoder = new TextEncoder();
function clean(value: string, maxBytes = 128): string {
  const text = value.split(/[?#]/, 1)[0]!.replace(/[\u0000-\u001f\u007f]/g, '');
  let result = '';
  let bytes = 0;
  for (const char of text) {
    bytes += encoder.encode(char).byteLength;
    if (bytes > maxBytes) break;
    result += char;
  }
  return result;
}
function id(): string {
  const bytes = new Uint8Array(16);
  globalThis.crypto.getRandomValues(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}
function bounded(value: number | undefined, fallback: number, min: number, max: number): number {
  return value !== undefined && Number.isFinite(value) ? Math.min(max, Math.max(min, Math.floor(value))) : fallback;
}

/** A single in-memory producer stream. Nothing is captured until RUM consent is granted. */
export function createRum(options: RumOptions): RumClient {
  const base = new URL(options.endpoint);
  if (!['https:', 'http:'].includes(base.protocol) || base.username || base.password || base.search || base.hash) {
    throw new TypeError('endpoint must be an HTTP(S) URL without credentials, query or fragment');
  }
  if (base.protocol === 'http:' && !['localhost', '127.0.0.1', '[::1]'].includes(base.hostname)) {
    throw new TypeError('non-loopback ingestion requires HTTPS');
  }
  const endpoint = base.href.replace(/\/$/, '');
  const traceOrigins = new Set<string>();
  for (const origin of options.traceOrigins ?? []) {
    const url = new URL(origin);
    if (url.origin !== origin || (url.protocol !== 'https:' && !(url.protocol === 'http:' && ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)))) {
      throw new TypeError('traceOrigins require exact HTTPS origins (HTTP loopback is allowed for fixtures)');
    }
    traceOrigins.add(origin);
    if (traceOrigins.size > 64) throw new TypeError('at most 64 trace origins are allowed');
  }
  if (!/^[\x21-\x7e]{32,256}$/.test(options.projectKey)) {
    throw new TypeError('projectKey requires 32..256 printable non-space ASCII bytes');
  }
  for (const value of [options.application, options.release, options.buildId]) {
    if (typeof value !== 'string' || !value.trim() || encoder.encode(value).byteLength > 128 || /[\u0000-\u001f\u007f]/.test(value)) {
      throw new TypeError('application, release and buildId require 1..128 UTF-8 bytes without control characters');
    }
  }
  const transport = options.transport ?? globalThis.fetch.bind(globalThis);
  const clock = options.clock ?? { wall: () => Date.now(), monotonic: () => performance.now() };
  const limits = {
    items: bounded(options.maxQueueItems, 256, 1, 4096),
    bytes: bounded(options.maxQueueBytes, 256 * 1024, 256, 4 * 1024 * 1024),
    batch: bounded(options.maxBatchItems, 64, 1, 256),
    batchBytes: bounded(options.maxBatchBytes, 64 * 1024, 1024, 256 * 1024),
    interval: bounded(options.flushIntervalMs, 5000, 0, 60_000),
    age: bounded(options.maxEventAgeMs, 60_000, 1, 3_600_000),
    retries: bounded(options.maxRetries, 2, 0, 5),
    delay: bounded(options.retryDelayMs, 250, 0, 30_000),
    timeout: bounded(options.requestTimeoutMs, 10_000, 1, 60_000),
  };
  const allowed = new Set(options.allowedAttributes ?? []);
  const captureFrames = createErrorFrameCapture(options.symbolArtifacts);
  let consent = false;
  let replayConsent = false;
  let replay: ReplayDriver | undefined;
  let replayLoading: { generation: number; promise: Promise<void> } | undefined;
  let replayFailure: string | null = null;
  let destroyed = false;
  let generation = 0;
  let session: Session | undefined;
  let bootstrap: Pick<Session, 'session_id' | 'ingest_token'> | undefined;
  let bootstrapping: { generation: number; promise: Promise<Session | undefined> } | undefined;
  let stream = '';
  let sequence = 0;
  let queue: Entry[] = [];
  let pending: Pending | undefined;
  let controller = new AbortController();
  let active: { generation: number; promise: Promise<void> } | undefined;
  let removeListeners: (() => void) | undefined;
  let instrumentationGeneration = 0;
  let instrumentationPaused = false;
  let instrumentationBoundary: number | undefined;
  let flushTimer: ReturnType<typeof setTimeout> | undefined;
  let startedAt: number | undefined;
  const stats = { queuedItems: 0, queuedBytes: 0, dropped: 0, sent: 0, retries: 0, failures: 0 };
  const live = (version: number) => consent && !destroyed && generation === version;
  function syncStats(): void {
    stats.queuedItems = queue.length;
    stats.queuedBytes = queue.reduce((total, entry) => total + entry.bytes, 0);
  }
  function clear(removeInstrumentation = true): void {
    instrumentationPaused = false;
    generation++;
    replay?.stop(); replay = undefined; replayLoading = undefined; replayFailure = null;
    bootstrapping = undefined;
    clearTimeout(flushTimer);
    flushTimer = undefined;
    controller.abort();
    controller = new AbortController();
    instrumentationGeneration++;
    instrumentationBoundary = typeof performance === 'undefined' ? 0 : performance.now();
    removeListeners?.();
    removeListeners = undefined;
    stats.dropped += queue.length;
    queue = [];
    pending = undefined;
    session = undefined;
    bootstrap = undefined;
    stream = '';
    sequence = 0;
    startedAt = undefined;
    syncStats();
    if (!removeInstrumentation && consent && !destroyed) instrument();
  }
  function retire(): void {
    clear();
    instrumentationPaused = true;
  }
  function addEvent(kind: EventKind, name: string, attributes: Record<string, unknown> = {}): void {
    if (consent && !destroyed && kinds.has(kind) && typeof name === 'string' && clean(name) && instrumentationPaused) {
      instrumentationPaused = false;
      instrument();
    }
    record(kind, name, attributes, false);
  }
  function record(kind: EventKind, name: string, attributes: Record<string, unknown>, internal: boolean, trace?: { trace_id: string; span_id: string }, frames?: ErrorFrame[]): void {
    if (!consent || destroyed || !kinds.has(kind) || typeof name !== 'string') return;
    const safeName = clean(name);
    if (!safeName) return;
    const safe: Record<string, Attribute> = Object.create(null) as Record<string, Attribute>;
    for (const [key, descriptor] of Object.entries(Object.getOwnPropertyDescriptors(attributes)).slice(0, 64)) {
      if ((!internal && !allowed.has(key)) || sensitive.test(key) || !/^[a-zA-Z][a-zA-Z0-9_.-]{0,63}$/.test(key) || !('value' in descriptor)) continue;
      const value: unknown = descriptor.value;
      if (typeof value === 'string') safe[key] = clean(value, 256);
      else if (typeof value === 'boolean' || (typeof value === 'number' && Number.isFinite(value))) safe[key] = value;
      if (Object.keys(safe).length === 32) break;
    }
    const wall = clock.wall();
    const monotonic = clock.monotonic();
    if (!Number.isFinite(wall) || wall < 0 || wall > 253_402_300_799_000 || !Number.isFinite(monotonic)) {
      stats.dropped++; return;
    }
    if (startedAt !== undefined && monotonic - startedAt > 604_800_000) { retire(); stats.dropped++; return; }
    startedAt ??= monotonic;
    const event: RumEvent = {
      id: id(), kind, wall_time_ms: Math.floor(wall), monotonic_ms: Math.floor(Math.max(0, monotonic - startedAt)),
      name: safeName, attributes: safe, trace_id: trace?.trace_id ?? null, span_id: trace?.span_id ?? null,
      ...(frames?.length && kind === 'error' ? { error_frames: frames } : {}),
    };
    const bytes = encoder.encode(JSON.stringify(event)).byteLength;
    if (bytes + 512 > limits.batchBytes || queue.length >= limits.items || stats.queuedBytes + bytes > limits.bytes) { stats.dropped++; return; }
    queue.push({ event, bytes, queuedAt: monotonic });
    syncStats();
    schedule();
  }
  function captureError(error: Error): void {
    if (!consent || destroyed) return;
    const version = generation;
    let name = 'Error';
    let attributes: Record<string, unknown> = {};
    if (options.sanitizeError) {
      try {
        const safe = options.sanitizeError(error);
        name = safe.name; attributes = safe.attributes ?? {};
      } catch { return; }
    }
    if (!live(version) || typeof name !== 'string' || !clean(name)) return;
    const frames = captureFrames(error);
    if (!live(version)) return;
    if (instrumentationPaused) { instrumentationPaused = false; instrument(); }
    record('error', name, attributes, false, undefined, frames);
  }
  function instrument(): void {
    if (typeof window === 'undefined') return;
    beginReplay();
    const cleanup: (() => void)[] = [];
    const version = instrumentationGeneration;
    const notBefore = instrumentationBoundary ?? 0;
    const accountBoundary = instrumentationBoundary !== undefined;
    const current = () => consent && !destroyed && version === instrumentationGeneration;
    if (options.instrumentation?.performance) {
      void import('./performance.js').then(({ observeVitals }) => {
        if (!consent || destroyed || version !== instrumentationGeneration) return;
        cleanup.push(observeVitals(metric => {
          if (current()) record('vital', metric.name, metric.attributes, true);
        }, { notBefore, accountBoundary }));
      }).catch(() => {});
    }
    if (options.instrumentation?.network) {
      void import('./network.js').then(({ observeNetwork }) => {
        if (!consent || destroyed || version !== instrumentationGeneration) return;
        cleanup.push(observeNetwork({ ingestEndpoint: endpoint, traceOrigins, notBefore, dropped: () => {
          if (consent && !destroyed && version === instrumentationGeneration) stats.dropped++;
        }, emit: event => {
          if (!consent || destroyed || version !== instrumentationGeneration) return;
          const attributes: Record<string, Attribute> = {
            method: event.method, duration_ms: event.duration, failed: event.failed, transport: event.transport,
          };
          if (event.status !== undefined) attributes.status_code = event.status;
          record('network', `HTTP ${event.method}`, attributes, true, event.trace);
        } }));
      }).catch(() => {});
    }
    if (options.instrumentation?.navigation) {
      const navigation = () => {
        if (!current()) return;
        try { addEvent('view', options.instrumentation?.routeName?.() ?? '/'); } catch { /* Route resolution and telemetry cannot change application navigation. */ }
      };
      for (const method of ['pushState', 'replaceState'] as const) {
        if (!window.history || typeof window.history[method] !== 'function') continue;
        const original = window.history[method];
        const wrapped: History[typeof method] = function(this: History, ...args: Parameters<History[typeof method]>) {
          const result = Reflect.apply(original, this, args);
          navigation();
          return result;
        };
        try { window.history[method] = wrapped; } catch { continue; }
        cleanup.push(() => { if (window.history[method] === wrapped) window.history[method] = original; });
      }
      const restore = (event: PageTransitionEvent) => {
        if (!current() || !event.persisted) return;
        record('lifecycle', 'page_restore', { persisted: true }, true);
        navigation();
      };
      const hide = (event: PageTransitionEvent) => {
        if (!current()) return;
        record('lifecycle', 'page_hide', { persisted: event.persisted }, true);
        void flush();
      };
      window.addEventListener('popstate', navigation);
      window.addEventListener('pageshow', restore);
      window.addEventListener('pagehide', hide);
      cleanup.push(() => window.removeEventListener('popstate', navigation), () => window.removeEventListener('pageshow', restore), () => window.removeEventListener('pagehide', hide));
      navigation();
    }
    if (options.instrumentation?.errors) {
      const onError = (event: ErrorEvent) => { if (!current()) return; if (event.error instanceof Error) captureError(event.error); else addEvent('error', 'Error'); };
      const onRejection = (event: PromiseRejectionEvent) => { if (!current()) return; if (event.reason instanceof Error) captureError(event.reason); else addEvent('error', 'Unhandled rejection'); };
      window.addEventListener('error', onError);
      window.addEventListener('unhandledrejection', onRejection);
      cleanup.push(() => window.removeEventListener('error', onError), () => window.removeEventListener('unhandledrejection', onRejection));
    }
    removeListeners = () => cleanup.forEach((remove) => {
      try { remove(); } catch { /* An application may lock a wrapped property; still dispose the other listeners. */ }
    });
  }
  function beginReplay(): void {
    if (!consent || !replayConsent || !options.replay?.enabled || destroyed || replay || replayFailure || replayLoading?.generation === generation) return;
    const version = generation;
    const loading = { generation: version, promise: Promise.resolve() };
    loading.promise = import('./replay.js').then(({ startReplay }) => {
      if (!live(version) || !replayConsent) return;
      const driver = startReplay(options.replay!, { live: () => live(version) && replayConsent,
        send: body => sendReplay(body, version), maxAgeMs: limits.age, expired: () => { if (live(version)) retire(); },
        ready: () => { queueMicrotask(() => { if (live(version)) schedule(); }); } });
      if (live(version) && replayConsent) replay = driver;
      else driver.stop();
    }).catch(() => { if (live(version)) replayFailure = 'recorder_unavailable'; });
    replayLoading = loading;
  }
  async function request(path: string, body: string, version: number, token?: string, bootstrapId?: string): Promise<{ status: number; headers: Headers; value: unknown }> {
    if (!live(version)) throw new Error('inactive');
    const local = new AbortController();
    const generationSignal = controller.signal;
    const abort = () => local.abort();
    generationSignal.addEventListener('abort', abort, { once: true });
    const timeout = setTimeout(abort, limits.timeout);
    try {
      const response = await transport(`${endpoint}${path}`, {
        method: 'POST', credentials: 'omit', mode: 'cors', redirect: 'error',
        headers: { 'content-type': 'application/json', 'x-artemis-project-key': options.projectKey,
          ...(token ? { authorization: `Bearer ${token}` } : {}), ...(bootstrapId ? { 'x-artemis-session-id': bootstrapId } : {}) },
        body, signal: local.signal,
      });
      let value: unknown;
      if (response.status === 200 || response.status === 201) {
        const reader = response.body?.getReader();
        if (!reader) throw new Error('missing receipt body');
        const cancelRead = () => { void reader.cancel().catch(() => {}); };
        local.signal.addEventListener('abort', cancelRead, { once: true });
        if (local.signal.aborted) cancelRead();
        try {
          const decoder = new TextDecoder();
          let text = '';
          let size = 0;
          for (;;) {
            const chunk = await reader.read();
            if (local.signal.aborted) throw new Error('response deadline exceeded');
            if (chunk.done) break;
            size += chunk.value.byteLength;
            if (size > 8192) { cancelRead(); throw new Error('receipt exceeds byte limit'); }
            text += decoder.decode(chunk.value, { stream: true });
          }
          value = JSON.parse(text + decoder.decode());
        } finally {
          local.signal.removeEventListener('abort', cancelRead);
          reader.releaseLock();
        }
      } else {
        void response.body?.cancel().catch(() => {});
      }
      return { status: response.status, headers: response.headers, value };
    } finally {
      clearTimeout(timeout);
      generationSignal.removeEventListener('abort', abort);
    }
  }
  async function pause(ms: number, version: number): Promise<void> {
    if (!live(version)) return;
    const signal = controller.signal;
    await new Promise<void>((resolve) => {
      const finish = () => { clearTimeout(timer); signal.removeEventListener('abort', finish); resolve(); };
      const timer = setTimeout(finish, ms);
      signal.addEventListener('abort', finish, { once: true });
    });
  }
  function ensureSession(version: number): Promise<Session | undefined> {
    if (!live(version)) return Promise.resolve(undefined);
    if (session) return Promise.resolve(session);
    if (bootstrapping?.generation === version) return bootstrapping.promise;
    const work = { generation: version, promise: Promise.resolve<Session | undefined>(undefined) };
    work.promise = (async () => {
      bootstrap ??= { session_id: id(), ingest_token: id() + id() };
      const expected = bootstrap;
      const response = await request('/v1/rum/sessions', JSON.stringify({ schema_version: 1, platform: 'web', application: options.application,
        release: options.release, build_id: options.buildId, consent: { rum: true, replay: replayConsent } }), version, expected.ingest_token, expected.session_id);
      if (!live(version)) return;
      if (response.status !== 201) {
        if (response.status < 500 && response.status !== 429) { stats.failures++; retire(); return; }
        throw Object.assign(new Error('bootstrap failed'), { retryAfter: retryDelay(response.headers) });
      }
      const value = response.value as Partial<Session> | null;
      if (!value || value.session_id !== expected.session_id || value.ingest_token !== expected.ingest_token
        || typeof value.expires_at_ms !== 'number' || !Number.isFinite(value.expires_at_ms) || value.expires_at_ms <= clock.wall()) throw new Error('invalid bootstrap');
      session = value as Session;
      stream = id();
      return session;
    })().finally(() => { if (bootstrapping === work) bootstrapping = undefined; });
    bootstrapping = work;
    return work.promise;
  }
  function retryDelay(headers: Headers): number {
    const seconds = Number(headers.get('retry-after'));
    return Number.isFinite(seconds) ? Math.min(30_000, Math.max(0, seconds * 1000)) : 0;
  }
  async function sendReplay(body: string, version: number): Promise<boolean> {
    const batch = JSON.parse(body) as { batch_id: string; stream_id: string; epoch: number; first_sequence: number; checkpoint: boolean; checkpoint_sequence: number; events: unknown[] };
    for (let attempt = 0; live(version) && replayConsent; attempt++) {
      let retryAfter = 0;
      try {
        if (session && session.expires_at_ms <= clock.wall()) { retire(); return false; }
        const identity = await ensureSession(version);
        if (!identity || !live(version)) return false;
        const response = await request(`/v1/rum/sessions/${identity.session_id}/replay`, body, version, identity.ingest_token);
        if (!live(version)) return false;
        if (response.status !== 200) {
          if (response.status === 401 || response.status === 404) { retire(); return false; }
          if (response.status < 500 && response.status !== 429) { replayFailure = 'upload_rejected'; replay?.stop(); return false; }
          retryAfter = retryDelay(response.headers);
          throw new Error('replay delivery failed');
        }
        const receipt = response.value as { duplicate?: unknown; chunk?: Record<string, unknown> } | null;
        const chunk = receipt?.chunk;
        if (typeof receipt?.duplicate !== 'boolean' || !chunk || chunk.batch_id !== batch.batch_id || chunk.stream_id !== batch.stream_id
          || chunk.epoch !== batch.epoch || chunk.first_sequence !== batch.first_sequence || chunk.last_sequence !== batch.first_sequence + batch.events.length - 1
          || chunk.checkpoint !== batch.checkpoint || chunk.checkpoint_sequence !== batch.checkpoint_sequence || chunk.codec !== 'rrweb@2.2.2'
          || chunk.privacy_policy_version !== 1 || typeof chunk.blob_id !== 'string' || !/^[a-f0-9]{32}$/.test(chunk.blob_id)) throw new Error('invalid replay receipt');
        return true;
      } catch (error) {
        if (!live(version)) return false;
        if (error instanceof Error && 'retryAfter' in error && typeof error.retryAfter === 'number') retryAfter = error.retryAfter;
        stats.failures++;
        if (attempt >= limits.retries) return false;
        stats.retries++;
        await pause(Math.max(retryAfter, Math.min(30_000, limits.delay * 2 ** attempt) * (0.5 + Math.random() * 0.5)), version);
      }
    }
    return false;
  }
  async function deliver(version: number): Promise<void> {
    for (let attempt = 0; live(version) && queue.length; ) {
      if (clock.monotonic() - queue[0]!.queuedAt > limits.age || (session && session.expires_at_ms <= clock.wall())) {
        retire();
        return;
      }
      let retryAfter = 0;
      try {
        const identity = await ensureSession(version);
        if (!identity || !live(version)) return;
        if (!pending) {
          const batchId = id();
          const envelope = { schema_version: 1, stream_id: stream, epoch: 0, batch_id: batchId, first_sequence: sequence };
          let bytes = encoder.encode(JSON.stringify({ ...envelope, events: [] })).byteLength;
          const events: RumEvent[] = [];
          for (const entry of queue.slice(0, limits.batch)) {
            const nextBytes = bytes + entry.bytes + (events.length ? 1 : 0);
            if (nextBytes > limits.batchBytes) break;
            events.push(entry.event);
            bytes = nextBytes;
          }
          pending = {
            batchId, count: events.length, first: sequence,
            body: JSON.stringify({ ...envelope, events }),
          };
        }
        const batch = pending;
        const response = await request(`/v1/rum/sessions/${identity.session_id}/events`, batch.body, version, identity.ingest_token);
        if (!live(version)) return;
        if (response.status !== 200) {
          if (response.status < 500 && response.status !== 429) { stats.failures++; retire(); return; }
          const seconds = Number(response.headers.get('retry-after'));
          retryAfter = Number.isFinite(seconds) ? Math.min(30_000, Math.max(0, seconds * 1000)) : 0;
          throw new Error('event delivery failed');
        }
        const receipt = response.value as Record<string, unknown>;
        if (!live(version)) return;
        if (receipt.batch_id !== batch.batchId || receipt.first_sequence !== batch.first || receipt.last_sequence !== batch.first + batch.count - 1 || typeof receipt.duplicate !== 'boolean') {
          throw new Error('invalid receipt');
        }
        queue.splice(0, batch.count);
        sequence += batch.count;
        stats.sent += batch.count;
        pending = undefined;
        syncStats();
        attempt = 0;
      } catch (error) {
        if (!live(version)) return;
        if (error instanceof Error && 'retryAfter' in error && typeof error.retryAfter === 'number') retryAfter = error.retryAfter;
        stats.failures++;
        if (attempt++ >= limits.retries) return;
        stats.retries++;
        await pause(Math.max(retryAfter, Math.min(30_000, limits.delay * 2 ** (attempt - 1)) * (0.5 + Math.random() * 0.5)), version);
      }
    }
  }
  function schedule(): void {
    if (flushTimer !== undefined || active?.generation === generation || !consent || destroyed || (!queue.length && !replay?.stats().queuedEvents) || !limits.interval) return;
    flushTimer = setTimeout(() => { flushTimer = undefined; void flush(); }, limits.interval);
  }
  function flush(): Promise<void> {
    clearTimeout(flushTimer);
    flushTimer = undefined;
    if (!consent || destroyed) return Promise.resolve();
    if (active?.generation === generation) return active.promise;
    const work = { generation, promise: Promise.resolve() };
    work.promise = (async () => {
      if (replayLoading) await replayLoading.promise;
      if (!live(work.generation)) return;
      await Promise.all([deliver(work.generation), replay?.flush()]);
    })().finally(() => {
      if (active === work) { active = undefined; schedule(); }
    });
    active = work;
    return work.promise;
  }
  return {
    setConsent(value) {
      if (destroyed) return;
      if (!value.rum) { consent = false; replayConsent = false; clear(); return; }
      if (consent && replayConsent !== value.replay) { replayConsent = value.replay; clear(false); return; }
      replayConsent = value.replay;
      if (!consent || instrumentationPaused) { consent = true; instrumentationPaused = false; instrument(); }
    },
    resetAccount() { if (!destroyed) clear(false); },
    startView: (name) => addEvent('view', name),
    addAction: (name, attributes) => addEvent('action', name, attributes),
    captureError,
    addEvent,
    flush,
    stop() { consent = false; replayConsent = false; clear(); },
    destroy() { consent = false; replayConsent = false; destroyed = true; clear(); },
    getStats: () => ({ ...stats, capturePaused: instrumentationPaused }),
    getReplayStats: () => ({ ...(replay?.stats() ?? { active: false, queuedBytes: 0, queuedEvents: 0, sent: 0, dropped: 0, gaps: 0, reason: null }), ...(replayFailure ? { reason: replayFailure } : {}) }),
  };
}
