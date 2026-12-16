import test from 'node:test';
import assert from 'node:assert/strict';
import { observeNetwork } from '../dist/network.js';

function fixture(transport) {
  const descriptors = new Map();
  const set = (name, value) => { descriptors.set(name, Object.getOwnPropertyDescriptor(globalThis, name)); Object.defineProperty(globalThis, name, { configurable: true, writable: true, value }); };
  const calls = [];
  const records = [];
  const original = transport ?? (async (input, init) => { calls.push({ input, init }); return new Response('app body', { status: 201 }); });
  const window = { fetch: original };
  class XHR extends EventTarget {
    status = 200;
    open(method, url) { this.opened = { method, url }; }
    send(body) { this.body = body; this.dispatchEvent(new Event('loadend')); }
  }
  set('window', window); set('document', { baseURI: 'https://app.example/home?SECRET_CANARY' }); set('XMLHttpRequest', XHR);
  const options = { ingestEndpoint: 'https://rum.example', traceOrigins: new Set(['https://api.example']), emit: record => records.push(record) };
  return { calls, records, original, window, XHR, options, restore: () => {
    for (const [name, descriptor] of descriptors) if (descriptor) Object.defineProperty(globalThis, name, descriptor); else delete globalThis[name];
  } };
}

test('fetch returns original response, retains only metadata, and restores application fetch', async () => {
  const f = fixture();
  try {
    const stop = observeNetwork(f.options);
    const response = await f.window.fetch('https://api.example/private?SECRET_CANARY', { method: 'POST', body: 'SECRET_CANARY', headers: { authorization: 'SECRET_CANARY' } });
    assert.equal(await response.text(), 'app body');
    assert.equal(f.records.length, 1);
    assert.equal(f.records[0].method, 'POST');
    assert.equal(f.records[0].status, 201);
    assert.ok(!JSON.stringify(f.records).includes('SECRET_CANARY'));
    assert.equal(f.calls[0].init.headers.traceparent, undefined);
    stop();
    assert.equal(f.window.fetch, f.original);
    await f.window.fetch('https://api.example/after');
    assert.equal(f.records.length, 1);
  } finally { f.restore(); }
});

test('trace propagation requires exact origin and no automatic redirects; existing tracing is preserved', async () => {
  const f = fixture();
  try {
    const stop = observeNetwork(f.options);
    await f.window.fetch('https://api.example/api', { redirect: 'error' });
    const traceparent = f.calls[0].init.headers.get('traceparent');
    assert.match(traceparent, /^00-[a-f0-9]{32}-[a-f0-9]{16}-01$/);
    assert.equal(f.records[0].trace.trace_id, traceparent.split('-')[1]);
    assert.equal(f.records[0].trace.span_id, traceparent.split('-')[2]);
    const cases = [
      ['https://api.example.evil/api', { redirect: 'error' }],
      ['https://api.example/api', { redirect: 'follow' }],
      ['https://api.example/api', { redirect: 'error', mode: 'no-cors' }],
      ['https://api.example/api', { redirect: 'error', headers: { traceparent: 'application-owned' } }],
    ];
    for (const [url, init] of cases) {
      await f.window.fetch(url, init);
      assert.equal(f.calls.at(-1).init, init);
      assert.equal(f.records.at(-1).trace, undefined);
    }
    const before = f.records.length;
    await f.window.fetch('https://rum.example/v1/rum/sessions', { redirect: 'error' });
    assert.equal(f.records.length, before);
    stop();
  } finally { f.restore(); }
});

test('revoke ignores in-flight callbacks, keeps later application wrappers, and preserves request errors', async () => {
  let reject;
  const f = fixture(() => new Promise((_, fail) => { reject = fail; }));
  try {
    const stop = observeNetwork(f.options);
    const instrumented = f.window.fetch;
    const pending = f.window.fetch('https://api.example/api');
    const laterWrapper = (...args) => instrumented(...args);
    f.window.fetch = laterWrapper;
    stop();
    assert.equal(f.window.fetch, laterWrapper);
    const error = new Error('application network error');
    reject(error);
    await assert.rejects(pending, candidate => candidate === error);
    assert.equal(f.records.length, 0);
  } finally { f.restore(); }
});

test('a failed telemetry callback cannot change successful application fetch', async () => {
  const f = fixture();
  try {
    const stop = observeNetwork({ ...f.options, emit: () => { throw new Error('telemetry failure'); } });
    assert.equal((await f.window.fetch('https://api.example')).status, 201);
    stop();
  } finally { f.restore(); }
});

test('XHR preserves open/send bodies and never copies URL or injects redirectable trace headers', () => {
  const f = fixture();
  try {
    const originalOpen = f.XHR.prototype.open;
    const stop = observeNetwork(f.options);
    const xhr = new f.XHR();
    xhr.open('POST', 'https://api.example/private?SECRET_CANARY');
    xhr.send('SECRET_CANARY');
    assert.equal(xhr.body, 'SECRET_CANARY');
    assert.equal(f.records.length, 1);
    assert.equal(f.records[0].transport, 'xhr');
    assert.equal(f.records[0].trace, undefined);
    assert.ok(!JSON.stringify(f.records).includes('SECRET_CANARY'));
    stop();
    assert.equal(f.XHR.prototype.open, originalOpen);
  } finally { f.restore(); }
});

test('capture of concurrent fetches is bounded without refusing application traffic', async () => {
  const resolvers = [];
  const f = fixture(() => new Promise(resolve => resolvers.push(resolve)));
  try {
    let dropped = 0;
    const stop = observeNetwork({ ...f.options, dropped: () => { dropped++; } });
    const calls = Array.from({ length: 300 }, () => f.window.fetch('https://api.example'));
    assert.equal(resolvers.length, 300);
    assert.equal(dropped, 44);
    resolvers.forEach(resolve => resolve(new Response('ok')));
    await Promise.all(calls);
    assert.equal(f.records.length, 256);
    stop();
  } finally { f.restore(); }
});
