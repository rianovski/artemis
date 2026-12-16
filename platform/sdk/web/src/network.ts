export interface NetworkRecord {
  method: string;
  duration: number;
  status?: number;
  failed: boolean;
  transport: 'fetch' | 'xhr' | 'resource';
  trace?: { trace_id: string; span_id: string };
}
export interface NetworkOptions {
  ingestEndpoint: string;
  traceOrigins: ReadonlySet<string>;
  emit(record: NetworkRecord): void;
  dropped?(): void;
  /** Ignore resources whose request started before this document-time boundary. */
  notBefore?: number;
}
const methods = new Set(['GET', 'HEAD', 'POST', 'PUT', 'PATCH', 'DELETE', 'OPTIONS', 'CONNECT', 'TRACE']);
const methodName = (method: string) => methods.has(method.toUpperCase()) ? method.toUpperCase() : 'OTHER';
function random(bytes: number): string {
  return Array.from(crypto.getRandomValues(new Uint8Array(bytes)), n => n.toString(16).padStart(2, '0')).join('');
}

/** Optional browser instrumentation. Raw URLs, request/response bodies and headers are never retained. */
export function observeNetwork(options: NetworkOptions): () => void {
  let active = true;
  const ingest = new URL(options.ingestEndpoint);
  const skip = (url: URL) => url.origin === ingest.origin && url.pathname.startsWith(ingest.pathname.replace(/\/$/, '') + '/v1/rum/');
  const report = (record: NetworkRecord) => { if (active) { try { options.emit(record); } catch { /* Telemetry must not change application request outcomes. */ } } };
  const dropped = () => { if (active) { try { options.dropped?.(); } catch { /* Keep application traffic independent from diagnostics. */ } } };
  const cleanups: (() => void)[] = [];
  let activeFetches = 0;
  const originalFetch = window.fetch;
  const wrappedFetch: typeof fetch = async function(input, init) {
    if (!active) return originalFetch.call(window, input, init);
    let url: URL;
    try { url = new URL(input instanceof Request ? input.url : String(input), document.baseURI); }
    catch { return originalFetch.call(window, input, init); }
    if (skip(url) || !['http:', 'https:'].includes(url.protocol)) return originalFetch.call(window, input, init);
    if (activeFetches >= 256) { dropped(); return originalFetch.call(window, input, init); }
    const method = methodName(init?.method ?? (input instanceof Request ? input.method : 'GET'));
    let trace: NetworkRecord['trace'];
    let outgoing = init;
    const redirect = init?.redirect ?? (input instanceof Request ? input.redirect : 'follow');
    const mode = init?.mode ?? (input instanceof Request ? input.mode : 'cors');
    // Fetch can forward custom headers on redirects. Only an application that
    // already forbids following redirects can receive automatic trace headers.
    if (options.traceOrigins.has(url.origin) && redirect !== 'follow' && mode !== 'no-cors') {
      try {
        const headers = new Headers(init?.headers ?? (input instanceof Request ? input.headers : undefined));
        if (!headers.has('traceparent') && !headers.has('tracestate')) {
          trace = { trace_id: random(16), span_id: random(8) };
          headers.set('traceparent', `00-${trace.trace_id}-${trace.span_id}-01`);
          outgoing = { ...init, headers };
        }
      } catch { /* Preserve the application's original request if instrumentation cannot prepare headers. */ }
    }
    const start = performance.now();
    activeFetches++;
    try {
      const response = await originalFetch.call(window, input, outgoing);
      report({ method, duration: Math.max(0, performance.now() - start), status: response.status, failed: false, transport: 'fetch', ...(trace ? { trace } : {}) });
      return response;
    } catch (error) {
      report({ method, duration: Math.max(0, performance.now() - start), failed: true, transport: 'fetch', ...(trace ? { trace } : {}) });
      throw error;
    } finally {
      activeFetches--;
    }
  };
  window.fetch = wrappedFetch;
  cleanups.push(() => { if (window.fetch === wrappedFetch) window.fetch = originalFetch; });

  if (typeof XMLHttpRequest !== 'undefined') {
    const prototype = XMLHttpRequest.prototype;
    const originalOpen = prototype.open;
    const originalSend = prototype.send;
    const requests = new WeakMap<XMLHttpRequest, { method: string }>();
    const pending = new Set<() => void>();
    const open = function(this: XMLHttpRequest, ...args: Parameters<XMLHttpRequest['open']>) {
      requests.delete(this);
      if (active) {
        try {
          const url = new URL(String(args[1]), document.baseURI);
          if (!skip(url) && ['http:', 'https:'].includes(url.protocol)) requests.set(this, { method: methodName(args[0]) });
        } catch { /* The native open method owns validation and its original exception. */ }
      }
      return Reflect.apply(originalOpen, this, args);
    } as XMLHttpRequest['open'];
    const send = function(this: XMLHttpRequest, body?: Document | XMLHttpRequestBodyInit | null) {
      const metadata = active ? requests.get(this) : undefined;
      if (!metadata) return originalSend.call(this, body);
      if (pending.size >= 256) { dropped(); return originalSend.call(this, body); }
      const start = performance.now();
      let failed = false;
      const error = () => { failed = true; };
      const dispose = () => {
        this.removeEventListener('error', error); this.removeEventListener('abort', error);
        this.removeEventListener('timeout', error); this.removeEventListener('loadend', done);
        pending.delete(dispose);
      };
      const done = () => {
        dispose();
        report({ method: metadata.method, duration: Math.max(0, performance.now() - start), status: this.status, failed, transport: 'xhr' });
      };
      this.addEventListener('error', error); this.addEventListener('abort', error);
      this.addEventListener('timeout', error); this.addEventListener('loadend', done);
      pending.add(dispose);
      try { return originalSend.call(this, body); }
      catch (error) { dispose(); throw error; }
    } as XMLHttpRequest['send'];
    prototype.open = open; prototype.send = send;
    cleanups.push(() => {
      for (const dispose of pending) dispose();
      if (prototype.open === open) prototype.open = originalOpen;
      if (prototype.send === send) prototype.send = originalSend;
    });
  }
  if (typeof PerformanceObserver !== 'undefined' && PerformanceObserver.supportedEntryTypes.includes('resource')) {
    const observer = new PerformanceObserver(entries => {
      if (!active) return;
      for (const entry of entries.getEntries() as PerformanceResourceTiming[]) {
        if (['fetch', 'xmlhttprequest'].includes(entry.initiatorType)) continue;
        if (entry.startTime < (options.notBefore ?? 0) || !Number.isFinite(entry.duration) || entry.duration < 0) continue;
        report({ method: 'GET', duration: entry.duration, failed: false, transport: 'resource' });
      }
    });
    try { observer.observe({ type: 'resource', buffered: false }); }
    catch { observer.disconnect(); }
    cleanups.push(() => { observer.disconnect(); observer.takeRecords(); });
  }
  return () => { active = false; cleanups.forEach(cleanup => cleanup()); };
}
