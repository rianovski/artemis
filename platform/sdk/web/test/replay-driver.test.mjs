import test from 'node:test';
import assert from 'node:assert/strict';
import { build } from 'esbuild';

const stub = `export function record(options) { return globalThis.testRecorder(options); }
record.mirror={getNode:()=>null}; record.takeFullSnapshot=()=>globalThis.testCheckpoint();`;
const source = (await build({ entryPoints: [new URL('../src/replay.ts', import.meta.url).pathname], bundle: true, write: false, platform: 'node', format: 'esm',
  plugins: [{ name: 'recorder-test-double', setup(builder) {
    builder.onResolve({ filter: /^rrweb$/ }, () => ({ path: 'rrweb', namespace: 'fixture' }));
    builder.onLoad({ filter: /.*/, namespace: 'fixture' }, () => ({ contents: stub, loader: 'js' }));
  } }] })).outputFiles[0].text;
const { startReplay } = await import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`);
const snapshot = emit => {
  emit({ type: 4, timestamp: 1000, data: { href: 'PRIVATE_URL', width: 800, height: 600 } });
  emit({ type: 2, timestamp: 1000, data: { node: { type: 0, id: 1, childNodes: [] }, initialOffset: { top: 0, left: 0 } } });
};
function environment() {
  globalThis.document = Object.assign(new EventTarget(), { visibilityState: 'visible' });
  globalThis.window = new EventTarget();
  globalThis.testRecorder = options => { snapshot(options.emit); return () => {}; };
  globalThis.testCheckpoint = () => {};
  return { live: () => true, ready: () => {}, maxAgeMs: 60000, expired: () => assert.fail('unexpected expiry'), send: async () => true };
}

test('recorder startup throw or missing disposer releases ownership for a subsequent client', () => {
  for (const mode of ['throw', 'undefined']) {
    const host = environment();
    globalThis.testRecorder = () => { if (mode === 'throw') throw new Error('initialization failed'); };
    const failed = startReplay({ enabled: true }, host);
    assert.equal(failed.stats().active, false);
    globalThis.testRecorder = options => { snapshot(options.emit); return () => {}; };
    const next = startReplay({ enabled: true }, host);
    assert.equal(next.stats().active, true);
    failed.stop(); next.stop();
  }
});

test('throwing recorder teardown cannot prevent purge, stop or ownership release', () => {
  const host = environment();
  globalThis.testRecorder = options => { snapshot(options.emit); return () => { throw new Error('teardown failed'); }; };
  const driver = startReplay({ enabled: true }, host);
  assert.ok(driver.stats().queuedEvents > 0);
  assert.doesNotThrow(() => driver.stop());
  assert.equal(driver.stats().queuedEvents, 0);
  assert.equal(driver.stats().active, false);
  globalThis.testRecorder = options => { snapshot(options.emit); return () => {}; };
  const next = startReplay({ enabled: true }, host);
  assert.equal(next.stats().active, true);
  next.stop();
});

test('checkpoint timer waits for initial snapshot and contains timer capture failure', () => {
  const host = environment();
  const set = globalThis.setInterval, clear = globalThis.clearInterval;
  const timers = new Set();
  let emit;
  globalThis.setInterval = callback => { timers.add(callback); return callback; };
  globalThis.clearInterval = callback => timers.delete(callback);
  globalThis.testRecorder = options => { emit = options.emit; return () => {}; };
  globalThis.testCheckpoint = () => { throw new Error('snapshot unavailable'); };
  let driver;
  try {
    driver = startReplay({ enabled: true }, host);
    assert.equal(timers.size, 0);
    snapshot(emit);
    assert.equal(timers.size, 1);
    assert.doesNotThrow(() => [...timers][0]());
    assert.equal(driver.stats().active, false);
    assert.equal(driver.stats().reason, 'recorder_error');
  } finally { driver?.stop(); globalThis.setInterval = set; globalThis.clearInterval = clear; }
});

test('unflushed replay expires without a network request and purges queued content', async () => {
  const host = environment();
  let driver, expirations = 0;
  host.maxAgeMs = 20;
  host.expired = () => { expirations++; driver.stop(); };
  host.send = async () => assert.fail('expired content uploaded');
  driver = startReplay({ enabled: true }, host);
  await new Promise(resolve => setTimeout(resolve, 60));
  assert.equal(expirations, 1);
  assert.equal(driver.stats().queuedEvents, 0);
  assert.equal(driver.stats().active, false);
});
