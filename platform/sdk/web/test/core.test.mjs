import test from 'node:test';
import assert from 'node:assert/strict';
import { createRum } from '../dist/index.js';

const consent = { rum: true, replay: false };
function harness(extra = {}) {
  const calls = [];
  let now = 1000;
  const transport = async (url, init) => {
    const body = JSON.parse(init.body);
    calls.push({ url, init, body });
    if (url.endsWith('/sessions')) return Response.json({ session_id: init.headers['x-artemis-session-id'], ingest_token: init.headers.authorization.slice(7), expires_at_ms: now + 60_000 }, { status: 201 });
    return Response.json({ batch_id: body.batch_id, first_sequence: body.first_sequence, last_sequence: body.first_sequence + body.events.length - 1, duplicate: false });
  };
  const client = createRum({ endpoint: 'https://rum.example', projectKey: 'p'.repeat(43), application: 'test', release: '1', buildId: 'build', transport, clock: { wall: () => now, monotonic: () => now }, retryDelayMs: 0, flushIntervalMs: 0, ...extra });
  return { client, calls, transport, advance: (ms) => { now += ms; } };
}

test('rejects insecure endpoints and metadata outside the server contract', () => {
  assert.throws(() => harness({ endpoint: 'http://remote.example' }), /HTTPS/);
  assert.throws(() => harness({ projectKey: 'short' }), /32\.\.256/);
  assert.throws(() => harness({ application: 'é'.repeat(65) }), /UTF-8/);
  assert.doesNotThrow(() => harness({ endpoint: 'http://127.0.0.1:9020', application: 'é'.repeat(64) }));
});

test('permanent rejections retire the queue without retrying invalid input', async () => {
  let calls = 0;
  const { client } = harness({ transport: async () => { calls++; return new Response('', { status: 403 }); } });
  client.setConsent(consent);
  client.addAction('denied');
  await client.flush();
  await client.flush();
  assert.equal(calls, 1);
  assert.equal(client.getStats().dropped, 1);
  assert.equal(client.getStats().retries, 0);
});

test('response deadline covers a stalled body after headers arrive', async () => {
  const h = harness();
  let cancelled = false;
  const { client } = harness({ maxRetries: 0, requestTimeoutMs: 5, transport: async (url, init) => {
    if (!url.endsWith('/events')) return h.transport(url, init);
    return new Response(new ReadableStream({
      start(controller) { controller.enqueue(new TextEncoder().encode('{')); },
      cancel() { cancelled = true; },
    }));
  } });
  client.setConsent(consent);
  client.addAction('one');
  await client.flush();
  assert.equal(cancelled, true);
  assert.equal(client.getStats().failures, 1);
  assert.equal(client.getStats().queuedItems, 1);
});

test('oversized receipts cannot cause an unbounded body read', async () => {
  let cancelled = false;
  const { client } = harness({ maxRetries: 0, transport: async () => new Response(new ReadableStream({
    start(controller) { controller.enqueue(new Uint8Array(8193)); },
    cancel() { cancelled = true; },
  }), { status: 201 }) });
  client.setConsent(consent);
  client.addAction('one');
  await client.flush();
  assert.equal(cancelled, true);
  assert.equal(client.getStats().failures, 1);
  assert.equal(client.getStats().sent, 0);
});

test('event names respect UTF-8 byte bounds', async () => {
  const { client, calls } = harness();
  client.setConsent(consent);
  client.addAction('é'.repeat(100));
  await client.flush();
  assert.equal(new TextEncoder().encode(calls[1].body.events[0].name).length, 128);
});

test('fractional browser clocks become integer milliseconds relative to this session', async () => {
  let now = 1000.9;
  const { client, calls } = harness({ clock: { wall: () => now, monotonic: () => now } });
  client.setConsent(consent);
  client.addAction('one');
  now += 10.5;
  client.addAction('two');
  await client.flush();
  assert.deepEqual(calls[1].body.events.map(e => [e.wall_time_ms, e.monotonic_ms]), [[1000, 0], [1011, 10]]);
  now = NaN;
  client.addAction('invalid');
  assert.equal(client.getStats().dropped, 1);
});

test('bootstrap retries reuse client identity and capability after an ambiguous commit', async () => {
  const h = harness();
  let fail = true;
  const { client } = harness({ transport: async (url, init) => {
    const response = await h.transport(url, init);
    if (url.endsWith('/sessions') && fail) { fail = false; throw new TypeError('lost bootstrap receipt'); }
    return response;
  } });
  client.setConsent(consent);
  client.addAction('one');
  await client.flush();
  const bootstraps = h.calls.filter(call => call.url.endsWith('/sessions'));
  assert.equal(bootstraps.length, 2);
  assert.equal(bootstraps[0].init.headers['x-artemis-session-id'], bootstraps[1].init.headers['x-artemis-session-id']);
  assert.equal(bootstraps[0].init.headers.authorization, bootstraps[1].init.headers.authorization);
  assert.equal(bootstraps[0].init.body, bootstraps[1].init.body);
  assert.equal(client.getStats().sent, 1);
});

test('batch byte cap splits UTF-8 events without gaps or oversized requests', async () => {
  const { client, calls } = harness({ maxBatchBytes: 2048, allowedAttributes: ['category'] });
  client.setConsent(consent);
  for (let i = 0; i < 30; i++) client.addAction('é'.repeat(64), { category: 'é'.repeat(128) });
  await client.flush();
  const batches = calls.filter(call => call.url.endsWith('/events'));
  assert.ok(batches.length > 1);
  let sequence = 0;
  for (const batch of batches) {
    assert.ok(Buffer.byteLength(batch.init.body) <= 2048);
    assert.equal(batch.body.first_sequence, sequence);
    sequence += batch.body.events.length;
  }
  assert.equal(sequence, 30);
  assert.equal(client.getStats().sent, 30);
});

test('automatic flush runs only while consented with queued data, and stops on revocation', async () => {
  const { client, calls } = harness({ flushIntervalMs: 5 });
  client.addAction('ignored');
  await new Promise(resolve => setTimeout(resolve, 15));
  assert.equal(calls.length, 0);
  client.setConsent(consent);
  client.addAction('sent');
  await new Promise(resolve => setTimeout(resolve, 30));
  assert.equal(client.getStats().sent, 1);
  client.addAction('revoked');
  client.setConsent({ rum: false, replay: false });
  await new Promise(resolve => setTimeout(resolve, 15));
  assert.equal(calls.length, 2);
  client.destroy();
});

test('consent gates all capture, sanitizer invocation, bootstrap and upload', async () => {
  let sanitized = 0;
  const { client, calls } = harness({ sanitizeError: () => { sanitized++; return { name: 'safe' }; } });
  client.startView('/private?secret=CANARY');
  client.addAction('click');
  client.addEvent('custom', 'custom');
  client.captureError(new Error('CANARY'));
  await client.flush();
  assert.equal(sanitized, 0);
  assert.equal(calls.length, 0);
  assert.equal(client.getStats().queuedItems, 0);
  client.setConsent({ rum: false, replay: true });
  client.addAction('still disabled');
  await client.flush();
  assert.equal(calls.length, 0);
  client.setConsent(consent);
  client.addAction('click');
  await client.flush();
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[0].body.consent, consent);
  assert.equal(calls[1].init.credentials, 'omit');
  assert.equal(calls[1].init.headers.authorization, calls[0].init.headers.authorization);
});

test('sanitizes before measuring or queueing; no raw error, sensitive fields, query or fragment on wire', async () => {
  const { client, calls } = harness({ allowedAttributes: ['route', 'token', 'password', 'nested', 'size', 'label', 'infinite', 'message'] });
  client.setConsent(consent);
  const attributes = { route: '/shop?CANARY_QUERY#CANARY_FRAGMENT', token: 'CANARY_TOKEN', password: 'CANARY_PASSWORD', nested: { secret: 'CANARY_NESTED' }, size: 3, label: 'x'.repeat(500), infinite: Infinity, message: 'CANARY_MESSAGE' };
  Object.defineProperty(attributes, 'getter', { enumerable: true, get() { throw new Error('must not access getter'); } });
  client.addEvent('custom', '/checkout?CANARY_NAME#CANARY_HASH', attributes);
  client.captureError(new Error('CANARY_ERROR'));
  const stats = client.getStats();
  assert.equal(stats.queuedItems, 2);
  await client.flush();
  assert.doesNotMatch(JSON.stringify(calls), /CANARY/);
  const events = calls[1].body.events;
  assert.equal(events[0].name, '/checkout');
  assert.deepEqual(events[0].attributes, { route: '/shop', size: 3, label: 'x'.repeat(256) });
  assert.equal(events[1].name, 'Error');
  assert.deepEqual(events[1].attributes, {});
  assert.equal(stats.queuedBytes, events.reduce((bytes, event) => bytes + new TextEncoder().encode(JSON.stringify(event)).length, 0));
  assert.match(events[0].id, /^[a-f0-9]{32}$/);
});

test('ambiguous event retry reuses exact body and batch identity, then advances acknowledged sequence', async () => {
  const h = harness({ maxBatchItems: 1 });
  let failed = false;
  const bodies = [];
  const transport = async (url, init) => {
    if (url.endsWith('/events')) {
      bodies.push(init.body);
      if (!failed) { failed = true; throw new Error('receipt lost after durable server commit'); }
    }
    const response = await h.transport(url, init);
    if (url.endsWith('/events') && bodies.length === 2) {
      const receipt = await response.json();
      return Response.json({ ...receipt, duplicate: true });
    }
    return response;
  };
  const client = harness({ transport, maxBatchItems: 1 }).client;
  client.setConsent(consent);
  client.addAction('one');
  client.addAction('two');
  await Promise.all([client.flush(), client.flush()]);
  assert.equal(bodies.length, 3);
  assert.equal(bodies[0], bodies[1]);
  assert.equal(JSON.parse(bodies[2]).first_sequence, 1);
  assert.notEqual(JSON.parse(bodies[0]).batch_id, JSON.parse(bodies[2]).batch_id);
  assert.equal(client.getStats().sent, 2);
  assert.equal(client.getStats().retries, 1);
});

test('revocation aborts in-flight upload and stale successful callback cannot mutate a new session', async () => {
  let release;
  let oldSignal;
  const h = harness();
  let blocked = true;
  const client = harness({ transport: async (url, init) => {
    if (url.endsWith('/events') && blocked) {
      blocked = false;
      oldSignal = init.signal;
      return new Promise((resolve) => { release = async () => resolve(await h.transport(url, init)); });
    }
    return h.transport(url, init);
  } }).client;
  client.setConsent(consent);
  client.addAction('old');
  const flush = client.flush();
  while (!release) await new Promise((resolve) => setImmediate(resolve));
  client.setConsent({ rum: false, replay: false });
  assert.equal(oldSignal.aborted, true);
  assert.equal(client.getStats().queuedItems, 0);
  client.addAction('revoked');
  client.setConsent(consent);
  client.addAction('new');
  await client.flush();
  await release();
  await flush;
  assert.equal(client.getStats().sent, 1);
  assert.equal(client.getStats().queuedItems, 0);
  assert.equal(client.getStats().retries, 0);
  assert.equal(h.calls.filter((call) => call.url.endsWith('/sessions')).length, 2);
});

test('revocation during bootstrap discards its capability and does not send events', async () => {
  let release;
  const h = harness();
  const client = harness({ transport: (url, init) => new Promise((resolve) => { release = async () => resolve(await h.transport(url, init)); }) }).client;
  client.setConsent(consent);
  client.addAction('old');
  const flush = client.flush();
  client.setConsent({ rum: false, replay: false });
  await release();
  await flush;
  assert.equal(h.calls.length, 1);
  assert.equal(client.getStats().sent, 0);
});

test('queue item and byte caps drop newest; TTL drops stale data before bootstrap', async () => {
  const h = harness({ maxQueueItems: 2, maxEventAgeMs: 5 });
  h.client.setConsent(consent);
  h.client.addAction('one');
  h.client.addAction('two');
  h.client.addAction('overflow');
  assert.equal(h.client.getStats().queuedItems, 2);
  assert.equal(h.client.getStats().dropped, 1);
  h.advance(6);
  await h.client.flush();
  assert.equal(h.calls.length, 0);
  assert.equal(h.client.getStats().dropped, 3);
  h.client.addAction('fresh');
  await h.client.flush();
  assert.equal(h.client.getStats().sent, 1);
  const tiny = harness({ maxQueueBytes: 256 });
  tiny.client.setConsent(consent);
  tiny.client.addAction('x'.repeat(160));
  assert.equal(tiny.client.getStats().queuedItems, 0);
  assert.equal(tiny.client.getStats().dropped, 1);
});

test('failed delivery retains a stable batch for the next explicit flush and caps retries', async () => {
  const h = harness();
  let fail = true;
  const sent = [];
  const client = harness({ maxRetries: 1, transport: async (url, init) => {
    if (url.endsWith('/events')) {
      sent.push(init.body);
      if (fail) return new Response('', { status: 503 });
    }
    return h.transport(url, init);
  } }).client;
  client.setConsent(consent);
  client.addAction('one');
  await client.flush();
  assert.equal(sent.length, 2);
  assert.equal(client.getStats().queuedItems, 1);
  fail = false;
  await client.flush();
  assert.equal(sent[0], sent[2]);
  assert.equal(client.getStats().sent, 1);
});

test('stop/restart uses a new capability/stream and resets sequence; destroy is permanent', async () => {
  const { client, calls } = harness();
  client.setConsent(consent);
  client.addAction('first');
  await client.flush();
  client.stop();
  client.addAction('stopped');
  await client.flush();
  assert.equal(calls.length, 2);
  client.setConsent(consent);
  client.addAction('second');
  await client.flush();
  assert.equal(calls.length, 4);
  assert.equal(calls[3].body.first_sequence, 0);
  assert.notEqual(calls[1].body.stream_id, calls[3].body.stream_id);
  assert.notEqual(calls[1].url, calls[3].url);
  client.destroy();
  client.setConsent(consent);
  client.addAction('destroyed');
  await client.flush();
  assert.equal(calls.length, 4);
});

test('invalid receipts cannot discard buffered events', async () => {
  const h = harness();
  const client = harness({ maxRetries: 0, transport: async (url, init) => url.endsWith('/events') ? Response.json({ batch_id: 'wrong', first_sequence: 0, last_sequence: 0, duplicate: false }) : h.transport(url, init) }).client;
  client.setConsent(consent);
  client.addAction('event');
  await client.flush();
  assert.equal(client.getStats().queuedItems, 1);
  assert.equal(client.getStats().sent, 0);
});

test('initial view/popstate/errors use additive listeners installed only with consent', async () => {
  const previous = globalThis.window;
  const target = new EventTarget();
  globalThis.window = target;
  try {
    const h = harness({ instrumentation: { navigation: true, errors: true, routeName: () => '/items/:id?CANARY' } });
    target.dispatchEvent(new Event('popstate'));
    assert.equal(h.client.getStats().queuedItems, 0);
    h.client.setConsent(consent);
    target.dispatchEvent(new Event('popstate'));
    const error = new Event('error');
    error.error = new Error('CANARY_ERROR');
    target.dispatchEvent(error);
    await h.client.flush();
    assert.equal(h.calls[1].body.events.length, 3);
    assert.doesNotMatch(JSON.stringify(h.calls), /CANARY/);
    h.client.stop();
    target.dispatchEvent(new Event('popstate'));
    assert.equal(h.client.getStats().queuedItems, 0);
  } finally { globalThis.window = previous; }
});
