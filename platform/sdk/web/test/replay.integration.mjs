import test from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import { build } from 'esbuild';
import { chromium } from 'playwright';

const bundle = (await build({ entryPoints: [new URL('../src/index.ts', import.meta.url).pathname], bundle: true, write: false, format: 'esm', platform: 'browser' })).outputFiles[0].text;
async function fixture({ loseReceipt = false, replayOptions = {}, holdReplay = false } = {}) {
  const sessions = [], rum = [], replay = [], held = [], errors = [];
  const server = http.createServer(async (request, response) => {
    if (request.url === '/sdk.js') { response.setHeader('content-type', 'text/javascript'); response.end(bundle); return; }
    if (request.url.startsWith('/v1/rum/')) {
      const pieces = [];
      for await (const piece of request) pieces.push(piece);
      const text = Buffer.concat(pieces).toString();
      const body = JSON.parse(text);
      response.setHeader('content-type', 'application/json');
      if (request.url.endsWith('/sessions')) {
        sessions.push({ body, identity: request.headers['x-artemis-session-id'] });
        response.writeHead(201);
        response.end(JSON.stringify({ session_id: request.headers['x-artemis-session-id'], ingest_token: request.headers.authorization.slice(7), expires_at_ms: Date.now() + 3600000 }));
      } else if (request.url.endsWith('/replay')) {
        replay.push({ body, text, session: request.url.split('/')[4] });
        const chunk = { ...body, blob_id: 'a'.repeat(32), last_sequence: body.first_sequence + body.events.length - 1 };
        delete chunk.events;
        if (holdReplay) { held.push(() => response.end(JSON.stringify({ chunk, duplicate: false }))); return; }
        if (loseReceipt && replay.length === 1) { response.destroy(); return; }
        response.end(JSON.stringify({ chunk, duplicate: replay.some((item, i) => i < replay.length - 1 && item.body.batch_id === body.batch_id) }));
      } else {
        rum.push({ body, session: request.url.split('/')[4] });
        response.end(JSON.stringify({ batch_id: body.batch_id, first_sequence: body.first_sequence, last_sequence: body.first_sequence + body.events.length - 1, duplicate: false }));
      }
      return;
    }
    response.setHeader('content-type', 'text/html');
    response.end(`<!doctype html><html><head><style>.fixture {display:flex;gap:12px;background:rgb(10,20,30)} #PRIVATE_ID {grid-column: PRIVATE_CSS_NAME}</style></head><body>
<main class="fixture PRIVATE_CLASS" id="PRIVATE_ID" data-private="PRIVATE_DATA" title="PRIVATE_TITLE"><p>PRIVATE_TEXT</p>
<input value="PRIVATE_INPUT"><textarea>PRIVATE_TEXTAREA</textarea><button onclick="window.PRIVATE_HANDLER=true">PRIVATE_BUTTON</button>
<div data-artemis-private>PRIVATE_BLOCKED<input value="PRIVATE_BLOCKED_INPUT"></div><canvas></canvas><svg><text>PRIVATE_SVG</text></svg></main>
<script type="module">import {createRum} from '/sdk.js';
window.createRum=createRum; window.options={endpoint:location.origin,projectKey:'p'.repeat(43),application:'fixture',release:'1',buildId:'build',flushIntervalMs:0,retryDelayMs:0,replay:{enabled:true,...${JSON.stringify(replayOptions)}}};
window.app=createRum(options);</script></body></html>`);
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const origin = `http://127.0.0.1:${server.address().port}`;
  const browser = await chromium.launch({ headless: true });
  const page = await browser.newPage();
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(`${origin}/PRIVATE_PATH?PRIVATE_QUERY#PRIVATE_FRAGMENT`);
  await page.waitForFunction(() => window.app);
  return { page, sessions, rum, replay, held, errors, close: async () => {
    held.forEach(release => release());
    await browser.close(); server.closeAllConnections(); await new Promise(resolve => server.close(resolve));
  } };
}
const grant = async page => {
  await page.evaluate(() => app.setConsent({ rum: true, replay: true }));
  await page.waitForFunction(() => app.getReplayStats().active);
};
const flush = page => page.evaluate(() => app.flush());

test('Chromium separate consent, shared bootstrap, masked snapshot and mutation upload', async () => {
  const f = await fixture();
  try {
    await flush(f.page);
    assert.equal(f.sessions.length, 0);
    await f.page.evaluate(async () => { app.setConsent({ rum: true, replay: false }); app.addAction('rum-only'); await app.flush(); });
    assert.equal(f.replay.length, 0);
    await grant(f.page);
    await f.page.evaluate(() => app.addAction('with-replay'));
    await flush(f.page);
    assert.equal(f.sessions.length, 2);
    assert.equal(f.sessions[0].body.consent.replay, false);
    assert.equal(f.sessions[1].body.consent.replay, true);
    assert.equal(f.replay[0].session, f.rum[1].session);
    const first = f.replay[0].body;
    assert.equal(first.checkpoint, true);
    assert.equal(first.first_sequence, 0);
    assert.ok(first.events.some(e => e.type === 2));
    await f.page.evaluate(() => {
      const element = document.createElement('section');
      element.innerHTML = '<a href="https://example.invalid/PRIVATE_LINK" style="color:rgb(44,55,66)">PRIVATE_MUTATION</a>';
      document.querySelector('main').append(element);
      document.querySelector('p').textContent = 'PRIVATE_CHANGED';
      document.querySelector('main').setAttribute('title', 'PRIVATE_NEW_TITLE');
      document.querySelector('input').value = 'PRIVATE_TYPED';
      document.querySelector('input').dispatchEvent(new Event('input', { bubbles: true }));
    });
    await f.page.waitForFunction(() => app.getReplayStats().queuedEvents > 0);
    await flush(f.page);
    const all = JSON.stringify(f.replay);
    assert.ok(!all.includes('PRIVATE'), all.slice(0, 1000));
    assert.ok(!all.includes('https://example.invalid'));
    assert.ok(all.includes('display:flex'));
    assert.ok(all.includes('rgb(44, 55, 66)'));
    assert.ok(f.replay.some(v => v.body.events.some(e => e.type === 3 && e.data.source === 0 && e.data.adds.length)));
    assert.deepEqual(f.errors, []);
  } finally { await f.close(); }
});

test('Chromium ambiguous receipt retries byte-identical chunk then continues sequence', async () => {
  const f = await fixture({ loseReceipt: true });
  try {
    await grant(f.page); await flush(f.page);
    assert.ok(f.replay.length >= 2);
    assert.equal(f.replay[0].text, f.replay[1].text);
    await f.page.evaluate(() => { document.querySelector('p').textContent = 'PRIVATE_NEXT'; });
    await f.page.waitForFunction(() => app.getReplayStats().queuedEvents > 0);
    await flush(f.page);
    assert.equal(f.replay[2].body.first_sequence, f.replay[0].body.events.length);
    assert.equal(f.replay[2].body.checkpoint_sequence, 0);
    assert.equal(f.replay[2].body.checkpoint, false);
  } finally { await f.close(); }
});

test('Chromium account reset and revoke fence pending replay and fresh capability', async () => {
  const f = await fixture({ holdReplay: true });
  try {
    await grant(f.page);
    await f.page.evaluate(() => { window.oldFlush = app.flush(); });
    await f.page.waitForFunction(() => app.getReplayStats().queuedEvents > 0);
    for (let i = 0; !f.held.length && i < 100; i++) await new Promise(resolve => setTimeout(resolve, 10));
    assert.equal(f.held.length, 1);
    await f.page.evaluate(async () => { app.resetAccount(); await oldFlush; });
    f.held[0]();
    await f.page.waitForFunction(() => app.getReplayStats().active);
    await f.page.evaluate(() => { window.newFlush = app.flush(); });
    for (let i = 0; f.held.length < 2 && i < 100; i++) await new Promise(resolve => setTimeout(resolve, 10));
    assert.equal(f.held.length, 2);
    assert.notEqual(f.replay[0].session, f.replay[1].session);
    assert.notEqual(f.replay[0].body.stream_id, f.replay[1].body.stream_id);
    await f.page.evaluate(async () => { app.setConsent({ rum: true, replay: false }); await newFlush; });
    assert.equal(await f.page.evaluate(() => app.getReplayStats().queuedEvents), 0);
    assert.equal(await f.page.evaluate(() => app.getReplayStats().active), false);
    f.held[1]();
    await f.page.evaluate(async () => { app.addAction('after-revoke'); await app.flush(); });
    assert.equal(f.sessions.at(-1).body.consent.replay, false);
    assert.equal(f.replay.length, 2);
  } finally { await f.close(); }
});

test('Chromium queue pressure pauses capture, bounds memory and restarts at explicit gap', async () => {
  const f = await fixture({ replayOptions: { maxChunkBytes: 48 * 1024, maxQueueBytes: 64 * 1024 } });
  try {
    await grant(f.page); await flush(f.page);
    await f.page.evaluate(async () => {
      for (let i = 0; i < 100; i++) {
        document.querySelector('p').textContent = 'PRIVATE_' + 'x'.repeat(1000);
        await new Promise(resolve => setTimeout(resolve, 1));
        if (!app.getReplayStats().active) break;
      }
    });
    const stats = await f.page.evaluate(() => app.getReplayStats());
    assert.equal(stats.reason, 'queue_limit');
    assert.ok(stats.queuedBytes <= 64 * 1024, String(stats.queuedBytes));
    await flush(f.page); await flush(f.page);
    const gap = f.replay.find(v => v.body.gap_reason === 'queue_limit');
    assert.ok(gap);
    assert.equal(gap.body.checkpoint, true);
    const before = f.replay[f.replay.indexOf(gap) - 1].body;
    assert.equal(gap.body.first_sequence, before.first_sequence + before.events.length + 1);
    assert.ok(!JSON.stringify(f.replay).includes('PRIVATE'));
  } finally { await f.close(); }
});

test('Chromium second recorder reports ownership conflict without corrupting first', async () => {
  const f = await fixture();
  try {
    await grant(f.page);
    await f.page.evaluate(async () => { window.second = createRum(options); second.setConsent({ rum: true, replay: true }); await second.flush(); });
    assert.equal(await f.page.evaluate(() => second.getReplayStats().reason), 'recorder_in_use');
    await flush(f.page);
    assert.equal(f.replay.length, 1);
    assert.equal(await f.page.evaluate(() => app.getReplayStats().active), true);
  } finally { await f.close(); }
});
