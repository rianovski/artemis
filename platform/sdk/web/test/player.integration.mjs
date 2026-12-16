import test from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import { createHash } from 'node:crypto';
import { mkdir, readFile } from 'node:fs/promises';
import { build } from 'esbuild';
import { chromium } from 'playwright';

const source = (await build({ stdin: { contents: `export {createRum} from './src/index.ts'; export {createReplayPlayer} from './src/player.ts';`,
  resolveDir: new URL('../', import.meta.url).pathname }, bundle: true, write: false, format: 'esm', platform: 'browser' })).outputFiles[0].text;
const frameHtml = await readFile(new URL('../dist/player/frame.html', import.meta.url));
const frameHeaders = JSON.parse(await readFile(new URL('../dist/player/headers.json', import.meta.url), 'utf8'));
function wrap(batch) {
  const body = JSON.stringify(batch);
  return { body, chunk: { ...batch, events: undefined, blob_id: batch.batch_id, last_sequence: batch.first_sequence + batch.events.length - 1,
    gap_from_sequence: null, decoded_bytes: Buffer.byteLength(body), sha256: createHash('sha256').update(body).digest('hex') } };
}
const batch = (sequence, events, checkpoint = false) => ({ schema_version: 1, codec: 'rrweb@2.2.2', privacy_policy_version: 1,
  stream_id: 'a'.repeat(32), epoch: 0, batch_id: (sequence + 1).toString(16).padStart(32, '0'), first_sequence: sequence,
  checkpoint, checkpoint_sequence: checkpoint ? sequence : 0, gap_reason: null, events });
const element = (id, tagName, attributes, childNodes = []) => ({ type: 2, id, tagName, attributes, childNodes });
function snapshot(timestamp, color = 'rgb(0, 0, 255)', extra = []) {
  return [ { type: 4, timestamp, data: { href: 'about:blank', width: 640, height: 480 } },
    { type: 2, timestamp: timestamp + 1, data: { initialOffset: { top: 0, left: 0 }, node: { type: 0, id: 1, childNodes: [
      element(2, 'html', {}, [element(3, 'head', {}), element(4, 'body', {}, [element(5, 'p', { style: `color:${color}` }, [{ type: 3, id: 6, textContent: 'MASKED' }]), ...extra])]),
    ] } } } ];
}
async function fixture({ hang = false } = {}) {
  const chunks = [], playerRequests = [], errors = [];
  const remote = http.createServer((request, response) => {
    playerRequests.push(request.url);
    if (request.url !== '/frame.html') { response.writeHead(404); response.end(); return; }
    if (hang) {
      response.writeHead(200, { 'content-type': 'text/html' });
      response.end('<!doctype html><script>addEventListener("message",e=>{if(e.ports[0])e.ports[0].postMessage({ready:1})})</script>'); return;
    }
    response.writeHead(200, { ...frameHeaders, 'content-type': 'text/html' }); response.end(frameHtml);
  });
  await new Promise(resolve => remote.listen(0, '127.0.0.1', resolve));
  const frameUrl = `http://127.0.0.1:${remote.address().port}/frame.html`;
  const server = http.createServer(async (request, response) => {
    if (request.url === '/sdk.js') { response.writeHead(200, { 'content-type': 'text/javascript' }); response.end(source); return; }
    if (request.url.startsWith('/v1/rum/')) {
      const pieces = []; for await (const part of request) pieces.push(part);
      const body = JSON.parse(Buffer.concat(pieces).toString());
      if (request.url.endsWith('/sessions')) {
        response.writeHead(201, { 'content-type': 'application/json' });
        response.end(JSON.stringify({ session_id: request.headers['x-artemis-session-id'], ingest_token: request.headers.authorization.slice(7), expires_at_ms: Date.now() + 60000 }));
      } else {
        assert.ok(request.url.endsWith('/replay'));
        const chunk = wrap(body); chunks.push(chunk);
        response.writeHead(200, { 'content-type': 'application/json' }); response.end(JSON.stringify({ chunk: chunk.chunk, duplicate: false }));
      }
      return;
    }
    response.writeHead(200, { 'content-type': 'text/html' });
    response.end(`<!doctype html><html><body><main style="display:flex"><p style="color:rgb(0,0,255)">PRIVATE_TEXT</p><input value="PRIVATE_INPUT"></main><div id="viewer" style="width:800px;height:500px"></div>
<script type="module">import {createRum,createReplayPlayer} from '/sdk.js';window.createReplayPlayer=createReplayPlayer;
window.rum=createRum({endpoint:location.origin,projectKey:'p'.repeat(43),application:'fixture',release:'1',buildId:'1',flushIntervalMs:0,replay:{enabled:true}});
window.frameUrl=${JSON.stringify(frameUrl)};window.ready=true;</script></body></html>`);
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await chromium.launch({ headless: true });
  const page = await browser.newPage();
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(`http://127.0.0.1:${server.address().port}`);
  await page.waitForFunction(() => window.ready);
  const init = () => page.evaluate(async hang => { window.player = await createReplayPlayer(document.querySelector('#viewer'), { frameUrl, commandTimeoutMs: hang ? 100 : 10000 }); }, hang);
  const inner = () => page.frames().find(frame => frame.url() === frameUrl)?.childFrames()[0];
  return { page, chunks, frameUrl, playerRequests, errors, init, inner, close: async () => {
    await browser.close(); server.closeAllConnections(); remote.closeAllConnections();
    await Promise.all([new Promise(resolve => server.close(resolve)), new Promise(resolve => remote.close(resolve))]);
  } };
}

test('real recorder chunks render, seek, play and purge inside a separate-origin sandbox', async () => {
  const f = await fixture();
  try {
    await f.page.evaluate(async () => { rum.setConsent({ rum: true, replay: true }); await rum.flush(); });
    await new Promise(resolve => setTimeout(resolve, 120));
    await f.page.evaluate(() => { const p = document.querySelector('main p'); p.textContent = 'PRIVATE_CHANGED_LONG'; p.style.color = 'rgb(255,0,0)'; });
    await f.page.waitForFunction(() => rum.getReplayStats().queuedEvents > 0);
    await f.page.evaluate(async () => { await rum.flush(); rum.stop(); });
    assert.equal(f.chunks.length, 2);
    await f.init();
    await f.page.evaluate(chunks => player.load(chunks), f.chunks);
    await f.page.evaluate(() => player.seek(1));
    assert.ok(f.inner());
    await f.inner().waitForSelector('main p');
    assert.equal(await f.inner().locator('main p').textContent(), '*'.repeat('PRIVATE_TEXT'.length));
    assert.equal(await f.inner().locator('main p').evaluate(p => getComputedStyle(p).color), 'rgb(0, 0, 255)');
    await f.page.evaluate(() => player.seek(player.getState().durationMs));
    assert.equal(await f.inner().locator('main p').evaluate(p => getComputedStyle(p).color), 'rgb(255, 0, 0)');
    assert.equal(await f.inner().locator('main p').textContent(), '*'.repeat('PRIVATE_CHANGED_LONG'.length));
    await mkdir(new URL('../../../artifacts/rum-replay/', import.meta.url), { recursive: true });
    await f.page.locator('#viewer').screenshot({ path: new URL('../../../artifacts/rum-replay/player-seek.png', import.meta.url).pathname });
    assert.ok(!await f.inner().locator('body').textContent().then(text => text.includes('PRIVATE')));
    assert.equal(await f.page.evaluate(() => document.querySelector('#viewer iframe').contentDocument), null);
    assert.equal(await f.page.evaluate(() => document.querySelector('#viewer iframe').getAttribute('sandbox')), 'allow-scripts allow-same-origin');
    assert.equal(await f.page.frames().find(frame => frame.url() === f.frameUrl).locator('iframe').getAttribute('sandbox'), 'allow-same-origin');
    await f.page.evaluate(async () => { await player.seek(0); await player.play(); });
    await f.page.waitForFunction(() => player.getState().phase === 'ended');
    await f.page.evaluate(() => player.reset());
    assert.equal(await f.page.evaluate(() => player.getState().phase), 'empty');
    assert.equal(await f.page.locator('#viewer iframe').isVisible(), false);
    await f.page.evaluate(() => player.destroy());
    assert.equal(await f.page.locator('#viewer iframe').count(), 0);
    assert.deepEqual(f.playerRequests, ['/frame.html']);
    assert.deepEqual(f.errors, []);
  } finally { await f.close(); }
});

test('player displays missing interval explicitly, seeks to next checkpoint and rejects forged digests', async () => {
  const f = await fixture();
  try {
    await f.init();
    const first = wrap(batch(0, snapshot(1000), true));
    const later = wrap(batch(3, snapshot(1400, 'rgb(0, 128, 0)'), true));
    const state = await f.page.evaluate(chunks => player.load(chunks), [later, first]);
    assert.equal(state.gaps[0].reason, 'missing_chunk');
    await f.page.evaluate(() => player.seek(200));
    assert.equal(await f.page.evaluate(() => player.getState().phase), 'gap');
    assert.equal(f.inner(), undefined);
    await f.page.evaluate(() => player.seek(401));
    await f.inner().waitForSelector('p');
    assert.equal(await f.inner().locator('p').evaluate(p => getComputedStyle(p).color), 'rgb(0, 128, 0)');
    const rejected = await f.page.evaluate(async chunks => {
      try { await player.load(chunks); return false; } catch { return true; }
    }, [{ ...first, chunk: { ...first.chunk, sha256: '0'.repeat(64) } }]);
    assert.equal(rejected, true);
    assert.equal(await f.page.evaluate(() => player.getState().phase), 'error');
    assert.equal(await f.page.locator('#viewer iframe').isVisible(), false);
    assert.deepEqual(f.playerRequests, ['/frame.html']);
  } finally { await f.close(); }
});

test('untrusted stored markup cannot execute scripts, contact network or access investigator DOM', async () => {
  const f = await fixture();
  try {
    await f.init();
    const target = new URL('/PRIVATE_EGRESS', f.frameUrl).href;
    const attack = snapshot(1000, 'rgb(0, 0, 255)', [
      element(10, 'script', { src: target }, [{ type: 3, id: 11, textContent: 'parent.parent.document.body.dataset.attacked="yes";fetch("' + target + '")' }]),
      element(12, 'img', { src: target, onerror: 'parent.parent.postMessage("ATTACK","*")' }),
      element(13, 'iframe', { src: target, srcdoc: '<script>fetch("' + target + '")</script>', sandbox: 'allow-scripts allow-same-origin' }),
      element(14, 'a', { href: 'javascript:alert(1)', onclick: 'alert(1)', style: `background-image:url(${target});color:red` }),
      element(15, 'input', { value: 'PRIVATE_CREDENTIAL', type: 'password', name: 'PRIVATE_NAME' }),
      element(16, 'style', {}, [{ type: 3, id: 17, textContent: `@import url(${target});*{background:url(${target})}` }]),
    ]);
    await f.page.evaluate(chunks => player.load(chunks), [wrap(batch(0, attack, true))]);
    await f.page.evaluate(() => player.seek(1));
    await f.inner().waitForSelector('body');
    assert.equal(await f.inner().locator('script,img,iframe,style').count(), 1); // rrweb injects its own static style.
    assert.equal(await f.inner().locator('input').inputValue(), '***');
    assert.ok(!await f.inner().locator('body').textContent().then(text => text.includes('PRIVATE')));
    assert.equal(await f.page.evaluate(() => document.body.dataset.attacked), undefined);
    assert.deepEqual(f.playerRequests, ['/frame.html']);
    assert.deepEqual(f.errors, []);
  } finally { await f.close(); }
});

test('player refuses investigator origin and insecure remote origins', async () => {
  const f = await fixture();
  try {
    const results = await f.page.evaluate(async () => Promise.all([location.origin + '/frame.html', 'http://remote.invalid/frame.html'].map(async frameUrl => {
      try { await createReplayPlayer(document.querySelector('#viewer'), { frameUrl }); return false; } catch { return true; }
    })));
    assert.deepEqual(results, [true, true]);
    assert.equal(await f.page.locator('#viewer iframe').count(), 0);
    assert.deepEqual(f.playerRequests, []);
  } finally { await f.close(); }
});

test('invalid replacement retires displayed and pending recordings before rejecting', async () => {
  const f = await fixture();
  try {
    await f.init();
    const chunks = [wrap(batch(0, snapshot(1000), true))];
    await f.page.evaluate(chunks => player.load(chunks), chunks);
    assert.equal(await f.page.locator('#viewer iframe').isVisible(), true);
    const result = await f.page.evaluate(async chunks => {
      const current = player.load(chunks);
      const invalid = player.load([{ body: 'x'.repeat(1048577) }]);
      const results = await Promise.allSettled([current, invalid]);
      return { outcomes: results.map(result => result.status), state: player.getState() };
    }, chunks);
    assert.deepEqual(result.outcomes, ['rejected', 'rejected']);
    assert.equal(result.state.phase, 'empty');
    assert.equal(await f.page.locator('#viewer iframe').isVisible(), false);
    assert.equal(f.inner(), undefined);
    await f.page.evaluate(chunks => player.load(chunks), chunks);
    assert.equal(await f.page.locator('#viewer iframe').isVisible(), true);
  } finally { await f.close(); }
});

test('unresponsive frame is destroyed at the command deadline', async () => {
  const f = await fixture({ hang: true });
  try {
    await f.init();
    const result = await f.page.evaluate(async () => {
      try { await player.play(); return false; } catch (error) { return error.message; }
    });
    assert.equal(result, 'player command deadline exceeded');
    assert.equal(await f.page.locator('#viewer iframe').count(), 0);
    assert.equal(await f.page.evaluate(() => player.getState().phase), 'empty');
  } finally { await f.close(); }
});
