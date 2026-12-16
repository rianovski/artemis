import test from 'node:test';
import assert from 'node:assert/strict';
import { createErrorFrameCapture } from '../dist/symbols.js';
import { createRum } from '../dist/index.js';

const asset = 'https://assets.example/PRIVATE_CANARY/app.abc.js';
const artifact = { artifactId: 'debug-123', url: asset };
const error = stack => Object.assign(new Error('PRIVATE_CANARY_MESSAGE'), { stack });
function harness(extra = {}) {
  const events = [];
  const client = createRum({ endpoint: 'https://rum.example', projectKey: 'a'.repeat(43), application: 'fixture', release: '1', buildId: 'build1',
    flushIntervalMs: 0, transport: async (url, init) => {
      const body = JSON.parse(init.body);
      if (url.endsWith('/sessions')) return Response.json({ session_id: init.headers['x-artemis-session-id'], ingest_token: init.headers.authorization.slice(7), expires_at_ms: Date.now() + 60000 }, { status: 201 });
      events.push(...body.events);
      return Response.json({ batch_id: body.batch_id, first_sequence: body.first_sequence, last_sequence: body.first_sequence + body.events.length - 1, duplicate: false });
    }, ...extra });
  return { client, events };
}

test('exact static artifacts capture only bounded zero-based V8/Firefox/Safari positions', () => {
  const capture = createErrorFrameCapture([{ ...artifact, architecture: 'web' }]);
  for (const stack of [
    `Error: PRIVATE_CANARY_MESSAGE\n    at PRIVATE_CANARY_FUNCTION (${asset}:12:34)`,
    `    at ${asset}:12:34`, `    at async ${asset}:12:34`,
    `PRIVATE_CANARY_FUNCTION@${asset}:12:34`, `@${asset}:12:34`,
  ]) {
    const frames = capture(error(stack));
    assert.deepEqual(frames, [{ artifact_id: 'debug-123', architecture: 'web', generated_line: 11, generated_column: 33 }]);
    assert.ok(!JSON.stringify(frames).includes('PRIVATE_CANARY'));
  }
  assert.deepEqual(capture(error(`    at fn (${asset}:100000:16777216)`)), [{ artifact_id: 'debug-123', architecture: 'web', generated_line: 99999, generated_column: 16777215 }]);
  assert.equal(capture(error(Array(90).fill(`    at fn (${asset}:1:1)`).join('\n'))).length, 64);
});

test('unknown, ambiguous, eval, message, path and out-of-bounds stack lines do not produce frames', () => {
  const capture = createErrorFrameCapture([artifact]);
  for (const stack of [
    `Error: PRIVATE_CANARY@${asset}:12:34`, `Error: ${asset}:12:34`,
    `    at fn (https://other.example/PRIVATE_CANARY/app.abc.js:1:1)`,
    `    at fn (${asset}?query=PRIVATE_CANARY:1:1)`, `    at fn (${asset}#PRIVATE_CANARY:1:1)`,
    `    at fn (file:///Users/PRIVATE_CANARY/app.abc.js:1:1)`, `    at fn (app.abc.js:1:1)`,
    `    at eval (eval at fn (${asset}:1:1), <anonymous>:1:1)`,
    `    at fn (${asset}:0:1)`, `    at fn (${asset}:1:0)`, `    at fn (${asset}:100001:1)`,
    `    at fn (${asset}:1:16777217)`, `    at fn (${asset}:1:1.5)`, `    at fn (${asset}:1:99999999999999999)`,
    'x'.repeat(32769), `    at ${asset}:1`,
  ]) assert.equal(capture(error(stack)), undefined, stack.slice(0, 160));
});

test('build bindings are copied and malformed or duplicate configuration fails at creation', () => {
  const configured = [{ ...artifact }];
  const capture = createErrorFrameCapture(configured);
  configured[0].artifactId = 'private-mutation'; configured[0].url = 'https://other.example/unknown.js';
  assert.equal(capture(error(`    at fn (${asset}:1:1)`))[0].artifact_id, 'debug-123');
  for (const entry of [
    { ...artifact, artifactId: '../private' }, { ...artifact, architecture: 'a'.repeat(65) },
    { ...artifact, url: 'file:///private/app.js' }, { ...artifact, url: 'http://remote.example/app.js' },
    { ...artifact, url: 'https://user:private@assets.example/app.js' }, { ...artifact, url: asset + '?private=1' },
    { ...artifact, url: asset + '#private' },
    { ...artifact, url: asset + '?' }, { ...artifact, url: asset + '#' }, { ...artifact, url: asset + '\n' },
  ]) assert.throws(() => createErrorFrameCapture([entry]));
  assert.throws(() => createErrorFrameCapture([artifact, artifact]));
  assert.throws(() => createErrorFrameCapture(Array(33).fill(artifact)));
});

test('default and revoked capture never read stack; opted-in manual errors transmit only typed fields', async () => {
  let reads = 0;
  const value = new Error('PRIVATE_CANARY_MESSAGE');
  Object.defineProperty(value, 'stack', { get() { reads++; return `Error\n    at PRIVATE_CANARY_FUNCTION (${asset}:3:5)`; } });
  const plain = harness(); plain.client.setConsent({ rum: true, replay: false }); plain.client.captureError(value); await plain.client.flush();
  assert.equal(reads, 0); assert.equal(plain.events[0].name, 'Error'); assert.ok(!('error_frames' in plain.events[0])); plain.client.destroy();
  const mapped = harness({ symbolArtifacts: [artifact] });
  mapped.client.captureError(value); assert.equal(reads, 0);
  mapped.client.setConsent({ rum: true, replay: false }); mapped.client.captureError(value); await mapped.client.flush();
  assert.equal(reads, 1);
  assert.deepEqual(mapped.events[0].error_frames, [{ artifact_id: 'debug-123', generated_line: 2, generated_column: 4 }]);
  assert.ok(!JSON.stringify(mapped.events).includes('PRIVATE_CANARY'));
  mapped.client.setConsent({ rum: false, replay: false }); mapped.client.captureError(value); assert.equal(reads, 1); mapped.client.destroy();
});

test('observed errors and promise rejections use the same explicit artifact capture path', async () => {
  const saved = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const window = new EventTarget(); Object.defineProperty(globalThis, 'window', { configurable: true, value: window });
  try {
    const { client, events } = harness({ symbolArtifacts: [artifact], instrumentation: { errors: true } });
    client.setConsent({ rum: true, replay: false });
    window.dispatchEvent(Object.assign(new Event('error'), { error: error(`    at fn (${asset}:2:3)`) }));
    window.dispatchEvent(Object.assign(new Event('unhandledrejection'), { reason: error(`fn@${asset}:4:5`) }));
    await client.flush();
    assert.deepEqual(events.map(event => event.error_frames[0].generated_line), [1, 3]);
    client.destroy();
  } finally { if (saved) Object.defineProperty(globalThis, 'window', saved); else delete globalThis.window; }
});

test('sanitizer/stack access cannot transfer an old error across consent or account boundaries', async () => {
  let client;
  let reads = 0;
  const value = new Error('PRIVATE_CANARY'); Object.defineProperty(value, 'stack', { configurable: true, get() { reads++; return `at ${asset}:1:1`; } });
  ({ client } = harness({ symbolArtifacts: [artifact], sanitizeError: () => { client.resetAccount(); return { name: 'SafeError' }; } }));
  client.setConsent({ rum: true, replay: false }); client.captureError(value); assert.equal(reads, 0); assert.equal(client.getStats().queuedItems, 0); client.destroy();
  ({ client } = harness({ symbolArtifacts: [artifact] }));
  Object.defineProperty(value, 'stack', { configurable: true, get() { client.setConsent({ rum: false, replay: false }); return `at ${asset}:1:1`; } });
  client.setConsent({ rum: true, replay: false }); client.captureError(value); assert.equal(client.getStats().queuedItems, 0); client.destroy();
});
