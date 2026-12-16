import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { mkdtemp, readFile, writeFile, rm, mkdir, copyFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { createServer as createSocket } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { setTimeout as delay } from 'node:timers/promises';
import { chromium } from 'playwright';
import { build } from 'esbuild';
import { createRum } from '../dist/index.js';
import sourceMap from 'source-map-js';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../../..');
const binary = resolve(process.env.ARTEMIS_RUM_BINARY ?? join(root, 'target/debug/artemis-rum'));
const tracesBinary = resolve(process.env.ARTEMIS_TRACES_BINARY ?? join(root, 'target/debug/artemis-traces'));
const scratch = await mkdtemp(join(tmpdir(), 'artemis-rum-'));
const keys = Array.from({ length: 8 }, () => randomBytes(32).toString('hex'));
const digest = value => createHash('sha256').update(value).digest('hex');
const checks = [];
let processHandle;
let tracesHandle;
let browser;
let output = '';
const propagatedTraces = [];
const traceToken = randomBytes(32).toString('hex');
const replayReaderToken = randomBytes(32).toString('hex');
const otherScopeReplayToken = randomBytes(32).toString('hex');
const symbolsWriterToken = randomBytes(32).toString('hex');
const playerBundle = (await build({ entryPoints: [join(root, 'sdk/web/src/player.ts')], bundle: true, write: false, format: 'esm', platform: 'browser' })).outputFiles[0].text;
const replayFrameRequests = [];
const replayFrameFixture = createServer(async (request, response) => {
  replayFrameRequests.push(request.url);
  if (request.url !== '/frame.html') { response.writeHead(404); response.end(); return; }
  const headers = JSON.parse(await readFile(join(root, 'sdk/web/dist/player/headers.json'), 'utf8'));
  response.writeHead(200, { ...headers, 'content-type': 'text/html' });
  response.end(await readFile(join(root, 'sdk/web/dist/player/frame.html')));
});
const replayBundle = (await build({ entryPoints: [join(root, 'sdk/web/src/index.ts')], bundle: true, write: false, format: 'esm', platform: 'browser' })).outputFiles[0].text;
const symbolBuild = await build({ entryPoints: [join(root, 'sdk/web/test/fixtures/symbol-fixture.ts')], bundle: true, write: false,
  outfile: 'symbol-app.js', sourcemap: 'external', minify: true, charset: 'utf8', format: 'esm', platform: 'browser' });
const symbolBundle = symbolBuild.outputFiles.find(file => file.path.endsWith('.js')).text;
const symbolMap = symbolBuild.outputFiles.find(file => file.path.endsWith('.map')).text;
let tracesBase;
const fixtureErrors = [];
function varint(value) {
  const bytes = [];
  do { const byte = value & 127; value >>>= 7; bytes.push(byte | (value ? 128 : 0)); } while (value);
  return Buffer.from(bytes);
}
const field = (number, bytes) => Buffer.concat([varint((number << 3) | 2), varint(bytes.length), bytes]);
async function exportBackendSpan(traceparent) {
  assert.match(traceparent, /^00-[a-f0-9]{32}-[a-f0-9]{16}-01$/);
  const [, trace, parent] = traceparent.split('-');
  const start = BigInt(Date.now()) * 1_000_000n;
  const times = Buffer.alloc(18);
  times[0] = 0x39; times.writeBigUInt64LE(start, 1);
  times[9] = 0x41; times.writeBigUInt64LE(start + 1_000_000n, 10);
  const span = Buffer.concat([field(1, Buffer.from(trace, 'hex')), field(2, randomBytes(8)),
    field(4, Buffer.from(parent, 'hex')), field(5, Buffer.from('fixture.pay')), Buffer.from([0x30, 2]), times]);
  const service = field(1, Buffer.concat([field(1, Buffer.from('service.name')), field(2, field(1, Buffer.from('rum-fixture-api')))]));
  const payload = field(1, Buffer.concat([field(1, service), field(2, field(2, span))]));
  const response = await fetch(tracesBase + '/v1/traces', { method: 'POST',
    headers: { 'content-type': 'application/x-protobuf', authorization: `Bearer ${traceToken}` },
    body: payload, signal: AbortSignal.timeout(5000) });
  assert.equal(response.status, 200);
  await response.arrayBuffer();
}
const fixture = createServer(async (request, response) => {
  if (request.url === '/player-sdk.js') {
    response.setHeader('content-type', 'text/javascript'); response.end(playerBundle);
  } else if (request.url === '/symbol-app.js') {
    response.setHeader('content-type', 'text/javascript'); response.end(symbolBundle);
  } else if (request.url === '/replay-sdk.js') {
    response.setHeader('content-type', 'text/javascript'); response.end(replayBundle);
  } else if (['/sdk.js', '/performance.js', '/network.js', '/symbols.js'].includes(request.url)) {
    response.setHeader('content-type', 'text/javascript');
    response.end(await readFile(join(root, 'sdk/web/dist', request.url === '/sdk.js' ? 'index.js' : request.url.slice(1))));
  } else if (request.url.startsWith('/api/pay')) {
    if (request.headers.traceparent) {
      propagatedTraces.push(request.headers.traceparent);
      try { await exportBackendSpan(request.headers.traceparent); }
      catch (error) { fixtureErrors.push(error.message); response.statusCode = 500; response.end(); return; }
    }
    response.setHeader('content-type', 'application/json');
    response.end('{"ok":true}');
  } else if (request.url === '/oracle.js') {
    response.setHeader('content-type', 'text/javascript');
    response.end(await readFile(join(root, 'sdk/web/node_modules/web-vitals/dist/web-vitals.js')));
  } else {
    response.setHeader('content-type', 'text/html');
    response.end('<!doctype html><title>RUM integration fixture</title><button id="action">Checkout</button>');
  }
});
async function port() {
  const socket = createSocket();
  socket.listen(0, '127.0.0.1');
  await once(socket, 'listening');
  const result = socket.address().port;
  await new Promise(resolve => socket.close(resolve));
  return result;
}
const reserved = new Set();
while (reserved.size < 6) reserved.add(await port());
const [ingestPort, queryPort, adminPort, tracesPort, tracesGrpc, tracesAdmin] = [...reserved];
tracesBase = `http://127.0.0.1:${tracesPort}`;
const ingest = `http://127.0.0.1:${ingestPort}`;
const query = `http://127.0.0.1:${queryPort}`;
const api = '/api/v1/rum/sessions';
const pub = '/v1/rum/sessions';
async function call(base, path, init = {}) {
  const response = await fetch(base + path, { ...init, signal: AbortSignal.timeout(5000) });
  const raw = await response.text();
  return { status: response.status, headers: response.headers, value: JSON.parse(raw), raw };
}
const reader = index => ({ authorization: `Bearer ${keys[index * 2 + 1]}` });
async function start() {
  processHandle = spawn(binary, ['--config', join(scratch, 'rum.toml')], { stdio: ['ignore', 'pipe', 'pipe'] });
  processHandle.stdout.on('data', chunk => { output += chunk; });
  processHandle.stderr.on('data', chunk => { output += chunk; });
  let spawnError;
  processHandle.on('error', error => { spawnError = error; });
  for (let i = 0; i < 150; i++) {
    if (spawnError) throw spawnError;
    if (processHandle.exitCode !== null) throw new Error(`server exited: ${output}`);
    try {
      if ((await call(`http://127.0.0.1:${adminPort}`, '/ready')).status === 200) return;
    } catch { /* The listener is not ready yet. */ }
    await delay(50);
  }
  throw new Error('RUM readiness deadline exceeded');
}
async function stop(signal) {
  if (!processHandle || processHandle.exitCode !== null || processHandle.signalCode !== null) return;
  const exited = once(processHandle, 'exit');
  processHandle.kill(signal);
  const [code, actualSignal] = await Promise.race([exited, delay(10_000, undefined, { ref: false }).then(() => { throw new Error('shutdown deadline exceeded'); })]);
  if (signal === 'SIGTERM') assert.equal(code, 0);
  else assert.equal(actualSignal, signal);
}
try {
  replayFrameFixture.listen(0, '127.0.0.1');
  await once(replayFrameFixture, 'listening');
  const frameUrl = `http://127.0.0.1:${replayFrameFixture.address().port}/frame.html`;
  fixture.listen(0, '127.0.0.1');
  await once(fixture, 'listening');
  const origin = `http://127.0.0.1:${fixture.address().port}`;
  const tracesConfig = `bind = "127.0.0.1:${tracesPort}"
grpc_bind = "127.0.0.1:${tracesGrpc}"
admin_bind = "127.0.0.1:${tracesAdmin}"
data_dir = ${JSON.stringify(join(scratch, 'traces'))}
maintenance_interval_secs = 3600
[[credentials]]
tenant = "rum-fixture"
token_sha256 = "${digest(traceToken)}"
access = "read_write"
`;
  await writeFile(join(scratch, 'traces.toml'), tracesConfig, { mode: 0o600 });
  tracesHandle = spawn(tracesBinary, ['--config', join(scratch, 'traces.toml')], { stdio: ['ignore', 'pipe', 'pipe'] });
  tracesHandle.stdout.on('data', chunk => { output += chunk; });
  tracesHandle.stderr.on('data', chunk => { output += chunk; });
  const traceStartupError = [];
  tracesHandle.on('error', error => traceStartupError.push(error));
  for (let attempt = 0; ; attempt++) {
    if (traceStartupError.length) throw traceStartupError[0];
    if (tracesHandle.exitCode !== null || attempt === 100) throw new Error('trace fixture did not become ready');
    try { if ((await fetch(`http://127.0.0.1:${tracesAdmin}/readyz`)).status === 200) break; } catch { /* Await listener readiness. */ }
    await delay(50);
  }
  let config = `ingest_bind = "127.0.0.1:${ingestPort}"
query_bind = "127.0.0.1:${queryPort}"
admin_bind = "127.0.0.1:${adminPort}"
data_dir = ${JSON.stringify(join(scratch, 'data'))}
deletion_ledger_dir = ${JSON.stringify(join(scratch, 'ledger'))}
deletion_anchor_dir = ${JSON.stringify(join(scratch, 'anchor'))}
max_requests_per_second = 1000
max_bootstraps_per_minute = 1000
`;
  for (let i = 0; i < 4; i++) {
    config += `
[[projects]]
tenant = "tenant${Math.floor(i / 2)}"
id = "project${i % 2}"
public_key_sha256 = "${digest(keys[i * 2])}"
origins = ["${origin}"]
platforms = ["web"]
[[credentials]]
tenant = "tenant${Math.floor(i / 2)}"
project = "project${i % 2}"
token_sha256 = "${digest(keys[i * 2 + 1])}"
permissions = ["rum:read", "privacy:erase"]
`;
  }
  config += `\n[[credentials]]\ntenant = "tenant0"\nproject = "project1"\ntoken_sha256 = "${digest(replayReaderToken)}"\npermissions = ["replay:read"]\n`;
  config += `\n[[credentials]]\ntenant = "tenant1"\nproject = "project0"\ntoken_sha256 = "${digest(otherScopeReplayToken)}"\npermissions = ["replay:read"]\n`;
  config += `\n[[credentials]]\ntenant = "tenant0"\nproject = "project1"\ntoken_sha256 = "${digest(symbolsWriterToken)}"\npermissions = ["symbols:write"]\n`;
  await writeFile(join(scratch, 'rum.toml'), config, { mode: 0o600 });
  const initializer = spawn(binary, ['--config', join(scratch, 'rum.toml'), '--init-storage'], { stdio: ['ignore', 'pipe', 'pipe'] });
  let initOutput = '';
  initializer.stdout.on('data', chunk => { initOutput += chunk; });
  initializer.stderr.on('data', chunk => { initOutput += chunk; });
  const [initCode] = await once(initializer, 'exit');
  assert.equal(initCode, 0, initOutput);
  await start();
  const uploads = [];
  let lost = false;
  let lostBootstrap = false;
  const client = createRum({
    endpoint: ingest, projectKey: keys[0], application: 'process-fixture', release: 'test', buildId: 'internal',
    allowedAttributes: ['category'], flushIntervalMs: 0, retryDelayMs: 0,
    transport: async (url, init) => {
      const request = { ...init, headers: { ...init.headers, origin } };
      const response = await fetch(url, request);
      if (url.endsWith('/sessions') && !lostBootstrap) {
        assert.equal(response.status, 201);
        await response.arrayBuffer();
        lostBootstrap = true;
        throw new TypeError('injected lost bootstrap acknowledgement after commit');
      }
      if (url.endsWith('/events')) {
        uploads.push({ url, request });
        if (!lost) {
          assert.equal(response.status, 200);
          await response.arrayBuffer();
          lost = true;
          throw new TypeError('injected lost acknowledgement after commit');
        }
      }
      return response;
    },
  });
  client.addAction('before consent');
  await client.flush();
  assert.equal((await call(query, api, { headers: reader(0) })).value.sessions.length, 0);
  client.setConsent({ rum: true, replay: false });
  client.startView('/checkout?token=SECRET_CANARY');
  client.addAction('pay', { category: 'cart', password: 'SECRET_CANARY' });
  client.captureError(new Error('SECRET_CANARY'));
  await client.flush();
  assert.equal(client.getStats().sent, 3);
  assert.equal(client.getStats().retries, 2);
  assert.equal(uploads.length, 2);
  assert.equal(uploads[0].request.body, uploads[1].request.body);
  assert.ok(!uploads[0].request.body.includes('SECRET_CANARY'));
  const batch = JSON.parse(uploads[0].request.body);
  const sessions = (await call(query, api, { headers: reader(0) })).value.sessions;
  assert.equal(sessions.length, 1);
  const session = sessions[0].id;
  const discovered = await call(query, `${api}/${session}/streams?limit=1`, { headers: reader(0) });
  assert.equal(discovered.status, 200);
  assert.equal(discovered.value.streams[0].stream_id, batch.stream_id);
  assert.equal(discovered.value.streams[0].next_sequence, 3);
  const afterStream = encodeURIComponent(discovered.value.streams[0].cursor);
  assert.equal((await call(query, `${api}/${session}/streams?after=${afterStream}`, { headers: reader(0) })).value.streams.length, 0);
  const eventPath = `${api}/${session}/events?stream_id=${batch.stream_id}`;
  assert.equal((await call(query, eventPath, { headers: reader(0) })).value.events.length, 3);
  for (let i = 1; i < 4; i++) {
    assert.equal((await call(query, api, { headers: reader(i) })).value.sessions.length, 0);
    assert.equal((await call(query, `${api}/${session}`, { headers: reader(i) })).status, 404);
  }
  assert.equal((await call(query, api, { headers: { authorization: `Bearer ${keys[0]}` } })).status, 401);
  assert.ok(!JSON.stringify(sessions).includes('capability_hash'));
  checks.push('consent and prequeue sanitization', 'four-scope read isolation', 'ambiguous bootstrap and event retries committed exactly once');

  await stop('SIGKILL');
  await copyFile(join(scratch, 'data/metadata.redb'), join(scratch, 'before-delete.redb'));
  await start();
  const replayed = await call(ingest, `${pub}/${session}/events`, uploads[0].request);
  assert.equal(replayed.status, 200);
  assert.equal(replayed.value.duplicate, true);
  assert.equal((await call(query, eventPath, { headers: reader(0) })).value.events.length, 3);
  const conflicting = structuredClone(batch);
  conflicting.events[0].name = 'changed';
  assert.equal((await call(ingest, `${pub}/${session}/events`, { ...uploads[0].request, body: JSON.stringify(conflicting) })).status, 409);
  for (let i = 0; i < 2; i++) assert.equal((await call(query, `${api}/${session}`, { method: 'DELETE', headers: reader(0) })).status, 200);
  await stop('SIGKILL');
  await start();
  assert.equal((await call(query, `${api}/${session}`, { headers: reader(0) })).status, 404);
  assert.equal((await call(ingest, `${pub}/${session}/events`, uploads[0].request)).status, 404);
  await stop('SIGTERM');
  await copyFile(join(scratch, 'before-delete.redb'), join(scratch, 'data/metadata.redb'));
  await start();
  assert.equal((await call(query, `${api}/${session}`, { headers: reader(0) })).status, 404);
  assert.equal((await call(ingest, `${pub}/${session}/events`, uploads[0].request)).status, 404);
  client.destroy();
  checks.push('SIGKILL recovery and durable dedup', 'idempotent deletion survives crash and denies late upload', 'old metadata restore applies current independent deletion witnesses');

  browser = await chromium.launch({ headless: true });
  const page = await browser.newPage();
  const requests = [];
  page.on('request', request => { if (request.url().startsWith(ingest)) requests.push(request); });
  await page.goto(origin);
  await page.evaluate(async ({ endpoint, projectKey }) => {
    const { createRum } = await import('/sdk.js');
    window.initialFetch = window.fetch;
    window.rum = createRum({ endpoint, projectKey, application: 'chromium-fixture', release: 'test', buildId: 'internal',
      traceOrigins: [location.origin], flushIntervalMs: 0,
      instrumentation: { navigation: true, errors: true, performance: true, network: true, routeName: () => '/checkout' } });
    window.rum.addAction('before consent');
    await window.rum.flush();
  }, { endpoint: ingest, projectKey: keys[2] });
  assert.equal(requests.length, 0);
  await page.evaluate(async () => {
    window.oracle = {};
    const vitals = await import('/oracle.js');
    for (const name of ['FCP', 'LCP', 'CLS', 'TTFB', 'INP']) vitals['on' + name](metric => { window.oracle[metric.name] = metric.value; }, { reportAllChanges: true });
    window.rum.setConsent({ rum: true, replay: false });
    document.querySelector('#action').addEventListener('click', () => window.rum.addAction('checkout'));
  });
  await page.waitForFunction(() => window.rum.getStats().queuedItems >= 2);
  await page.waitForFunction(() => window.fetch !== window.initialFetch);
  await page.click('#action');
  await page.evaluate(async () => {
    await fetch('/api/pay?SECRET_CANARY', { method: 'POST', redirect: 'error', body: 'SECRET_CANARY' });
    await new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      xhr.open('GET', '/api/pay?SECRET_CANARY');
      xhr.addEventListener('loadend', resolve);
      xhr.addEventListener('error', reject);
      xhr.send();
    });
  });
  await page.waitForFunction(() => window.rum.getStats().queuedItems >= 3);
  const stats = await page.evaluate(async () => { await window.rum.flush(); return window.rum.getStats(); });
  assert.ok(stats.sent >= 3);
  assert.equal(stats.failures, 0);
  const browserSessions = (await call(query, api, { headers: reader(1) })).value.sessions;
  assert.equal(browserSessions.length, 1);
  const browserSession = browserSessions[0].id;
  const browserStreams = (await call(query, `${api}/${browserSession}/streams`, { headers: reader(1) })).value.streams;
  const browserEvents = (await call(query, `${api}/${browserSession}/events?stream_id=${browserStreams[0].stream_id}`, { headers: reader(1) })).value.events;
  const oracle = await page.evaluate(() => window.oracle);
  const networks = browserEvents.filter(event => event.kind === 'network');
  assert.ok(networks.some(event => event.attributes.transport === 'xhr'));
  const traced = networks.find(event => event.trace_id);
  assert.equal(propagatedTraces.length, 1);
  assert.equal(propagatedTraces[0], `00-${traced.trace_id}-${traced.span_id}-01`);
  assert.deepEqual(fixtureErrors, []);
  const backendTrace = await call(tracesBase, `/api/traces/${traced.trace_id}`, { headers: { authorization: `Bearer ${traceToken}` } });
  assert.equal(backendTrace.status, 200);
  const backendSpan = backendTrace.value.batches.flatMap(resource => resource.scopeSpans.flatMap(scope => scope.spans))[0];
  assert.equal(Buffer.from(backendSpan.traceId, 'base64').toString('hex'), traced.trace_id);
  assert.equal(Buffer.from(backendSpan.parentSpanId, 'base64').toString('hex'), traced.span_id);
  assert.equal(backendSpan.name, 'fixture.pay');
  assert.ok(!JSON.stringify(browserEvents).includes('SECRET_CANARY'));
  for (const name of ['TTFB', 'FCP']) {
    const metric = browserEvents.filter(event => event.kind === 'vital' && event.name === name).at(-1);
    assert.ok(metric?.attributes.available, `${name} should be measured in Chromium`);
    assert.ok(Math.abs(metric.attributes.value - oracle[name]) < 0.01, `${name} differs from upstream numeric measurement`);
  }
  const beforeRevocation = requests.length;
  await page.evaluate(async () => {
    window.rum.setConsent({ rum: false, replay: false });
    window.dispatchEvent(new PopStateEvent('popstate'));
    window.rum.addAction('after revocation');
    await window.rum.flush();
    window.rum.destroy();
    if (window.fetch !== window.initialFetch) throw new Error('fetch hook survived consent revocation');
  });
  assert.equal(requests.length, beforeRevocation);
  const denied = await page.evaluate(async ({ endpoint, projectKey }) => {
    try {
      await fetch(endpoint + '/v1/rum/sessions', { method: 'POST', headers: { 'content-type': 'application/json', 'x-artemis-project-key': projectKey }, body: '{}' });
      return false;
    } catch { return true; }
  }, { endpoint: ingest, projectKey: randomBytes(32).toString('hex') });
  assert.equal(denied, true);
  checks.push('real Chromium CORS bootstrap/upload', 'browser click and navigation instrumentation', 'TTFB/FCP match pinned web-vitals oracle in Chromium', 'fetch/XHR sanitized metadata and allowlisted W3C context reach fixture backend', 'RUM network trace ID resolves to durable Artemis backend span and matching parent', 'browser revocation and rejected public key');
  const symbolBinding = new URLSearchParams({ platform: 'web', application: 'symbol-fixture', release: 'symbol-release', build_id: 'symbol-build', artifact_id: 'fixture-debug-id' });
  const symbolUpload = await call(query, `/api/v1/rum/symbols?${symbolBinding}`, { method: 'POST',
    headers: { authorization: `Bearer ${symbolsWriterToken}`, 'content-type': 'application/json' }, body: symbolMap });
  assert.equal(symbolUpload.status, 201, JSON.stringify(symbolUpload.value));
  assert.equal(symbolUpload.value.artifact.sha256, digest(symbolMap));
  await page.evaluate(async ({ endpoint, projectKey }) => {
    const { createRum } = await import('/sdk.js');
    const { failForSymbols } = await import('/symbol-app.js');
    window.symbolRum = createRum({ endpoint, projectKey, application: 'symbol-fixture', release: 'symbol-release', buildId: 'symbol-build',
      symbolArtifacts: [{ artifactId: 'fixture-debug-id', url: location.origin + '/symbol-app.js' }],
      instrumentation: { errors: true }, flushIntervalMs: 0 });
    symbolRum.setConsent({ rum: true, replay: false });
    try { failForSymbols(); } catch (error) { symbolRum.captureError(error); }
    await symbolRum.flush();
    setTimeout(() => failForSymbols(), 0);
  }, { endpoint: ingest, projectKey: keys[2] });
  await page.waitForFunction(() => symbolRum.getStats().queuedItems > 0);
  await page.evaluate(() => symbolRum.flush());
  const symbolSession = (await call(query, api, { headers: reader(1) })).value.sessions.find(value => value.start.application === 'symbol-fixture');
  assert.ok(symbolSession);
  const symbolTimeline = (await call(query, `${api}/${symbolSession.id}/timeline`, { headers: reader(1) })).value.events;
  assert.equal(symbolTimeline.length, 2);
  assert.ok(!JSON.stringify(symbolTimeline).includes('SECRET_CANARY'));
  assert.ok(!JSON.stringify(symbolTimeline).includes('/symbol-app.js'));
  const symbolOracle = new sourceMap.SourceMapConsumer(JSON.parse(symbolMap));
  for (const item of symbolTimeline) {
    const [frame] = item.event.error_frames;
    assert.equal(frame.artifact_id, 'fixture-debug-id');
    const expected = symbolOracle.originalPositionFor({ line: frame.generated_line + 1, column: frame.generated_column });
    assert.equal(expected.line, 3);
    const symbolPath = `${api}/${symbolSession.id}/errors/${item.event.id}/symbols?stream_id=${item.stream_id}&epoch=${item.epoch}&sequence=${item.sequence}`;
    const result = await call(query, symbolPath, { headers: reader(1) });
    assert.equal(result.status, 200, JSON.stringify(result.value));
    const resolved = result.value.frames[0];
    assert.equal(resolved.status, 'resolved');
    assert.equal(resolved.original_line, expected.line - 1);
    assert.equal(resolved.original_column, expected.column);
    assert.equal(resolved.source_label.split('/').at(-1), 'symbol-fixture.ts');
    assert.equal(resolved.name ?? null, expected.name);
    assert.equal(resolved.artifact_sha256, symbolUpload.value.artifact.sha256);
    assert.equal((await call(query, symbolPath, { headers: reader(0) })).status, 404);
    assert.ok(!JSON.stringify(result.value).includes('SECRET_CANARY'));
  }
  await page.evaluate(() => symbolRum.destroy());
  checks.push('manual and observed Chromium errors send only configured artifact IDs and bounded UTF-16 positions',
    'Rust collector resolves exact stored errors against the shipped esbuild map and independent source-map-js oracle',
    'stored-error symbolication enforces tenant/project and omits raw stack, asset URL, function and source contents');
  await page.evaluate(async ({ endpoint, projectKey }) => {
    const { createRum } = await import('/replay-sdk.js');
    document.body.insertAdjacentHTML('beforeend', '<main id="PRIVATE_ATTRIBUTE"><p style="color:rgb(0,0,255)">SECRET_CANARY</p><input value="SECRET_CANARY"><a href="https://example.invalid/SECRET_CANARY">SECRET_CANARY</a></main>');
    let loseReceipt = true;
    window.replayRum = createRum({ endpoint, projectKey, application: 'replay-fixture', release: 'test', buildId: 'internal',
      replay: { enabled: true }, flushIntervalMs: 0, retryDelayMs: 0,
      transport: async (url, init) => {
        const response = await fetch(url, init);
        if (url.endsWith('/replay') && loseReceipt && response.ok) {
          loseReceipt = false; await response.arrayBuffer(); throw new TypeError('lost replay acknowledgement after commit');
        }
        return response;
      } });
    replayRum.setConsent({ rum: true, replay: true });
    replayRum.addAction('replay-check');
    await replayRum.flush();
  }, { endpoint: ingest, projectKey: keys[2] });
  const replaySession = (await call(query, api, { headers: reader(1) })).value.sessions.find(value => value.start.application === 'replay-fixture');
  assert.ok(replaySession);
  const replayPath = `${api}/${replaySession.id}/replay`;
  const replayHeaders = { authorization: `Bearer ${replayReaderToken}` };
  assert.equal((await call(query, replayPath, { headers: reader(1) })).status, 403);
  assert.equal((await call(query, `${api}/${replaySession.id}/streams`, { headers: replayHeaders })).status, 403);
  let replayPage = await call(query, replayPath, { headers: replayHeaders });
  assert.equal(replayPage.status, 200);
  assert.equal(replayPage.value.chunks.length, 1, JSON.stringify(replayPage.value));
  assert.equal(await page.evaluate(() => replayRum.getStats().retries), 1);
  const firstChunk = replayPage.value.chunks[0];
  const snapshot = await call(query, `${replayPath}/${firstChunk.blob_id}`, { headers: replayHeaders });
  assert.equal(snapshot.status, 200);
  assert.ok(snapshot.value.events.some(event => event.type === 2));
  assert.ok(!JSON.stringify(snapshot.value).includes('SECRET_CANARY'));
  assert.ok(!JSON.stringify(snapshot.value).includes('PRIVATE_ATTRIBUTE'));
  await page.evaluate(() => { const p = document.querySelector('main p'); p.textContent = 'SECRET_CANARY_MUTATION'; p.style.color = 'rgb(255,0,0)'; });
  await page.waitForFunction(() => replayRum.getReplayStats().queuedEvents > 0);
  await page.evaluate(() => replayRum.flush());
  replayPage = await call(query, replayPath, { headers: replayHeaders });
  assert.equal(replayPage.value.chunks.length, 2);
  assert.equal(replayPage.value.chunks[1].checkpoint_sequence, firstChunk.first_sequence);
  assert.equal(replayPage.value.chunks[1].first_sequence, firstChunk.last_sequence + 1);
  const playbackChunks = [];
  for (const descriptor of replayPage.value.chunks) {
    const decoded = await call(query, `${replayPath}/${descriptor.blob_id}`, { headers: replayHeaders });
    assert.equal(decoded.status, 200);
    assert.equal(Buffer.byteLength(decoded.raw), descriptor.decoded_bytes);
    assert.equal(digest(decoded.raw), descriptor.sha256);
    playbackChunks.push({ chunk: descriptor, body: decoded.raw });
    assert.equal((await call(query, `${replayPath}/${descriptor.blob_id}`, { headers: { authorization: `Bearer ${otherScopeReplayToken}` } })).status, 404);
  }
  const investigator = await browser.newPage();
  await investigator.goto(origin);
  await investigator.evaluate(async ({ frameUrl, chunks }) => {
    const { createReplayPlayer } = await import('/player-sdk.js');
    const viewer = document.createElement('div'); viewer.id = 'replay-viewer'; viewer.style.cssText = 'width:800px;height:500px'; document.body.append(viewer);
    window.replayPlayer = await createReplayPlayer(viewer, { frameUrl });
    await replayPlayer.load(chunks);
  }, { frameUrl, chunks: playbackChunks });
  const snapshotTimestamp = snapshot.value.events.find(event => event.type === 2).timestamp;
  const startTimestamp = snapshot.value.events[0].timestamp;
  await investigator.evaluate(position => replayPlayer.seek(position), snapshotTimestamp - startTimestamp);
  const innerReplay = () => investigator.frames().find(frame => frame.url() === frameUrl)?.childFrames()[0];
  assert.ok(innerReplay());
  await innerReplay().waitForSelector('main p');
  assert.equal(await innerReplay().locator('main p').textContent(), '*'.repeat('SECRET_CANARY'.length));
  assert.equal(await innerReplay().locator('main p').evaluate(p => getComputedStyle(p).color), 'rgb(0, 0, 255)');
  assert.equal(await innerReplay().locator('input').inputValue(), '***');
  assert.equal(await innerReplay().locator('main a').getAttribute('href'), null);
  await investigator.evaluate(() => replayPlayer.seek(replayPlayer.getState().durationMs));
  assert.equal(await innerReplay().locator('main p').textContent(), '*'.repeat('SECRET_CANARY_MUTATION'.length));
  assert.equal(await innerReplay().locator('main p').evaluate(p => getComputedStyle(p).color), 'rgb(255, 0, 0)');
  assert.ok(!await innerReplay().locator('body').textContent().then(text => text.includes('SECRET_CANARY')));
  assert.equal(await investigator.evaluate(() => document.querySelector('#replay-viewer iframe').contentDocument), null);
  assert.equal(await investigator.locator('#replay-viewer iframe').getAttribute('sandbox'), 'allow-scripts allow-same-origin');
  assert.equal(await investigator.frames().find(frame => frame.url() === frameUrl).locator('iframe').getAttribute('sandbox'), 'allow-same-origin');
  assert.deepEqual(replayFrameRequests, ['/frame.html']);
  checks.push('actual private Rust replay response bytes match descriptors and render through dedicated-origin player',
    'isolated player seeks stored snapshots/mutations with masked text/input, preserved computed styles and no URL egress');
  await stop('SIGKILL'); await start();
  assert.deepEqual((await call(query, replayPath, { headers: replayHeaders })).value, replayPage.value);
  assert.deepEqual((await call(query, `${replayPath}/${firstChunk.blob_id}`, { headers: replayHeaders })).value, snapshot.value);
  assert.equal((await call(query, `${api}/${replaySession.id}`, { method: 'DELETE', headers: reader(1) })).status, 200);
  assert.equal((await call(query, `${replayPath}/${firstChunk.blob_id}`, { headers: replayHeaders })).status, 404);
  await investigator.evaluate(() => replayPlayer.reset());
  assert.equal(await investigator.evaluate(() => replayPlayer.getState().phase), 'empty');
  assert.equal(await investigator.locator('#replay-viewer iframe').isVisible(), false);
  assert.equal(innerReplay(), undefined);
  await investigator.evaluate(() => replayPlayer.destroy());
  assert.equal(await investigator.locator('#replay-viewer iframe').count(), 0);
  await investigator.close();
  checks.push('service erase denies private replay reads and player reset/destroy purges displayed replay');
  await page.evaluate(() => { document.querySelector('main p').textContent = 'SECRET_CANARY_AFTER_ERASE'; });
  await page.waitForFunction(() => replayRum.getReplayStats().queuedEvents > 0);
  await page.evaluate(() => replayRum.flush());
  assert.equal(await page.evaluate(() => replayRum.getStats().capturePaused), true);
  assert.equal(await page.evaluate(() => replayRum.getReplayStats().queuedEvents), 0);
  await page.evaluate(() => replayRum.destroy());
  checks.push('real rrweb Chromium snapshots/mutations stored by Rust collector', 'shared RUM/replay session and independent replay reader authorization',
    'lost replay receipt retries exact chunk with one durable blob', 'replay read survives SIGKILL with identical metadata/payload', 'erase denies stale recorder capability and purges browser queue');
  await browser.close();
  browser = undefined;
  await stop('SIGTERM');
  for (const key of keys) assert.ok(!output.includes(key));
  assert.ok(!output.includes(traceToken));
  assert.ok(!output.includes(replayReaderToken));
  assert.ok(!output.includes(otherScopeReplayToken));
  assert.ok(!output.includes(symbolsWriterToken));
  assert.ok(!output.includes('SECRET_CANARY'));
  checks.push('bounded graceful shutdown without credentials or payload in logs');
  const result = { status: 'pass', checks, browser: 'Chromium', pilot: false };
  const artifact = join(root, 'artifacts/rum-foundation/process-browser.json');
  await mkdir(dirname(artifact), { recursive: true });
  await writeFile(artifact, JSON.stringify(result, null, 2) + '\n');
  console.log(JSON.stringify(result, null, 2));
} finally {
  if (browser) await browser.close();
  if (processHandle?.exitCode === null && processHandle?.signalCode === null) await stop('SIGKILL');
  if (tracesHandle?.exitCode === null && tracesHandle?.signalCode === null) {
    const exit = once(tracesHandle, 'exit'); tracesHandle.kill('SIGTERM');
    await Promise.race([exit, delay(5000, undefined, { ref: false }).then(() => tracesHandle.kill('SIGKILL'))]);
  }
  replayFrameFixture.closeAllConnections();
  await new Promise(resolve => replayFrameFixture.close(resolve));
  fixture.closeAllConnections();
  await new Promise(resolve => fixture.close(resolve));
  await rm(scratch, { recursive: true, force: true });
}
