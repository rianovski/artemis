import test from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import { readFile } from 'node:fs/promises';
import { chromium } from 'playwright';

async function fixture({ rejectBootstrap = false, interval = 0 } = {}) {
  const batches = [];
  let bootstrapRequests = 0;
  const slow = [];
  const html = `<!doctype html><html><body><h1>Lifecycle fixture</h1><button id="action">Action</button><a id="away" href="/away">Away</a>
<script type="module">
import {createRum} from '/dist/index.js';
window.documentNonce = crypto.randomUUID();
window.persistedRestores = 0;
addEventListener('pageshow', event => { if (event.persisted) window.persistedRestores++; });
window.nativeFetch = window.fetch;
window.wallAdvance = 0;
window.nativePush = history.pushState;
window.originalPushCalls = 0;
const original = history.pushState;
history.pushState = function(...args) { window.originalPushCalls++; return Reflect.apply(original,this,args); };
window.route = () => location.pathname.startsWith('/cart') ? '/cart' : location.pathname.startsWith('/orders') ? '/orders/:id' : '/products/:id';
window.app = createRum({ endpoint: location.origin,projectKey:'a'.repeat(43),application:'fixture',release:'1',buildId:'1',flushIntervalMs:${interval},
  clock:{wall:()=>Date.now()+window.wallAdvance,monotonic:()=>performance.now()},
  instrumentation:{navigation:true,network:true,performance:true,routeName:() => window.route()} });
app.setConsent({rum:true,replay:false});
</script></body></html>`;
  const server = http.createServer(async (request,response) => {
    const url = new URL(request.url,'http://localhost');
    if (url.pathname.startsWith('/dist/')) {
      try { response.setHeader('content-type','text/javascript'); response.end(await readFile(new URL(`../dist/${url.pathname.slice(6)}`,import.meta.url))); }
      catch { response.writeHead(404); response.end(); }
      return;
    }
    if (url.pathname === '/slow') { slow.push(response); return; }
    if (url.pathname === '/new') { response.end('new account request'); return; }
    if (url.pathname === '/away') { response.setHeader('content-type','text/html'); response.end('<!doctype html><h1>Away</h1><a href="/products/return">Return</a>'); return; }
    if (url.pathname.startsWith('/v1/rum/')) {
      const chunks = [];
      for await (const chunk of request) chunks.push(chunk);
      const body = JSON.parse(Buffer.concat(chunks).toString());
      response.setHeader('content-type','application/json');
      if (url.pathname === '/v1/rum/sessions') {
        bootstrapRequests++;
        if (rejectBootstrap) { response.writeHead(403); response.end(JSON.stringify({error:'Forbidden'})); return; }
        response.writeHead(201);
        response.end(JSON.stringify({session_id:request.headers['x-artemis-session-id'],ingest_token:request.headers.authorization.slice(7),expires_at_ms:Date.now()+60000}));
      } else {
        batches.push({session:url.pathname.split('/')[4],...body});
        response.end(JSON.stringify({batch_id:body.batch_id,first_sequence:body.first_sequence,last_sequence:body.first_sequence+body.events.length-1,duplicate:false}));
      }
      return;
    }
    response.setHeader('content-type','text/html');
    response.setHeader('cache-control','max-age=60');
    response.end(html);
  });
  await new Promise(resolve => server.listen(0,'127.0.0.1',resolve));
  const origin = `http://127.0.0.1:${server.address().port}`;
  const browser = await chromium.launch({headless:true,channel:'chromium',ignoreDefaultArgs:['--disable-back-forward-cache']});
  const context = await browser.newContext();
  const open = async () => {
    const page = await context.newPage();
    await page.goto(`${origin}/products/PRIVATE_PATH?PRIVATE_QUERY#PRIVATE_FRAGMENT`);
    await page.waitForFunction(allowPaused => window.app && (window.fetch !== window.nativeFetch || (allowPaused && window.app.getStats().capturePaused)), rejectBootstrap);
    return page;
  };
  const flush = page => page.evaluate(async () => { await window.app.flush(); });
  return {origin,batches,slow,context,open,flush,get bootstrapRequests() { return bootstrapRequests; },close:async()=> {
    for (const response of slow) response.end('old request');
    await browser.close();
    await new Promise(resolve=>server.close(resolve));
  }};
}
const events = batches => batches.flatMap(batch => batch.events);

async function until(check) {
  for (let n=0;n<100;n++) { if (check()) return; await new Promise(resolve=>setTimeout(resolve,10)); }
  assert.fail('browser fixture condition did not become true');
}

test('real Chromium SPA history keeps native semantics, template views and later wrappers', async () => {
  const f = await fixture();
  try {
    const page = await f.open();
    await f.flush(page);
    const before = events(f.batches).filter(e=>e.kind==='view').length;
    const result = await page.evaluate(async () => {
      const value = history.pushState({app:1},'', '/cart?PRIVATE_QUERY');
      history.replaceState({app:2},'', '/orders/PRIVATE_PATH');
      let exception;
      try { history.pushState({},'', 'https://other.invalid/PRIVATE_PATH'); } catch(error) { exception=error.name; }
      return {value,exception,state:history.state,calls:originalPushCalls};
    });
    assert.equal(result.value,undefined);
    assert.equal(result.exception,'SecurityError');
    assert.deepEqual(result.state,{app:2});
    assert.equal(result.calls,2);
    await f.flush(page);
    assert.deepEqual(events(f.batches).filter(e=>e.kind==='view').slice(before).map(e=>e.name),['/cart','/orders/:id']);
    await page.goBack();
    await f.flush(page);
    assert.equal(events(f.batches).filter(e=>e.kind==='view').at(-1).name,'/products/:id');
    const later = await page.evaluate(() => {
      const wrapped = history.pushState;
      window.laterCalls=0;
      window.laterWrapper=function(...args) { window.laterCalls++; return Reflect.apply(wrapped,this,args); };
      history.pushState=window.laterWrapper;
      app.setConsent({rum:false,replay:false});
      const preserved=history.pushState===window.laterWrapper;
      history.pushState({},'', '/cart');
      return {preserved,calls:window.laterCalls};
    });
    assert.deepEqual(later,{preserved:true,calls:1});
    assert.ok(!JSON.stringify(f.batches).includes('PRIVATE_'));
  } finally { await f.close(); }
});

test('real Chromium account reset fences old requests and buffered navigation metrics', async () => {
  const f = await fixture();
  try {
    const page = await f.open();
    await page.click('#action');
    await f.flush(page);
    const oldSession = f.batches[0].session;
    await page.evaluate(() => {
      app.addAction('discard-old-account');
      window.oldRequest=fetch('/slow').then(response=>response.text());
    });
    await until(()=>f.slow.length===1);
    await page.evaluate(() => { app.resetAccount(); app.addAction('new-account'); });
    await page.waitForFunction(()=>app.getStats().queuedItems>=2);
    f.slow[0].end('old account response');
    await page.evaluate(async()=> { await window.oldRequest; });
    // Allow optional modules to install for the new generation before new traffic.
    await page.waitForFunction(()=>window.fetch !== window.nativeFetch);
    await page.evaluate(async()=> { await fetch('/new'); });
    await f.flush(page);
    const current = f.batches.filter(batch=>batch.session!==oldSession);
    assert.ok(current.length>0);
    assert.equal(new Set(current.map(batch=>batch.session)).size,1);
    const captured=events(current);
    assert.ok(captured.some(event=>event.name==='new-account'));
    assert.ok(!captured.some(event=>event.name==='discard-old-account'));
    assert.equal(captured.filter(event=>event.kind==='network' && event.attributes.transport==='fetch').length,1);
    for (const name of ['TTFB','FCP','LCP']) {
      const reports=captured.filter(event=>event.kind==='vital' && event.name===name);
      assert.ok(reports.length>0,`${name} missing report`);
      assert.ok(reports.every(event=>event.attributes.available===false && event.attributes.reason==='account_boundary' && !('value' in event.attributes)),`${name} copied a pre-account navigation`);
    }
    assert.ok(current.every(batch=>batch.stream_id!==f.batches[0].stream_id));
    assert.ok(!JSON.stringify(f.batches).includes('PRIVATE_'));
  } finally { await f.close(); }
});

test('real Chromium reload and tabs isolate sessions while bfcache preserves document context', async () => {
  const f = await fixture();
  try {
    const first = await f.open();
    await first.evaluate(()=>app.addAction('first-tab'));
    await f.flush(first);
    const initial=f.batches.find(batch=>batch.events.some(event=>event.name==='first-tab'));
    const second = await f.open();
    await second.evaluate(()=>app.addAction('second-tab'));
    await f.flush(second);
    const other=f.batches.find(batch=>batch.events.some(event=>event.name==='second-tab'));
    assert.notEqual(initial.session,other.session);
    assert.notEqual(initial.stream_id,other.stream_id);
    await first.reload();
    await first.waitForFunction(()=>window.app && window.fetch !== window.nativeFetch);
    await first.evaluate(()=>app.addAction('after-reload'));
    await f.flush(first);
    const reloaded=f.batches.find(batch=>batch.events.some(event=>event.name==='after-reload'));
    assert.notEqual(initial.session,reloaded.session);
    const nonce=await first.evaluate(()=>documentNonce);
    await first.click('#away');
    await first.waitForURL('**/away');
    await first.goBack({waitUntil:'commit'});
    await first.waitForFunction(()=>window.app && window.fetch !== window.nativeFetch);
    assert.equal(await first.evaluate(()=>documentNonce),nonce,JSON.stringify(await first.evaluate(()=>performance.getEntriesByType('navigation')[0]?.notRestoredReasons?.toJSON())));
    assert.equal(await first.evaluate(()=>persistedRestores),1);
    await first.evaluate(()=>app.addAction('after-bfcache'));
    await f.flush(first);
    const restored=f.batches.find(batch=>batch.events.some(event=>event.name==='after-bfcache'));
    assert.equal(restored.session,reloaded.session);
    assert.equal(restored.stream_id,reloaded.stream_id);
    assert.ok(events(f.batches).some(event=>event.kind==='lifecycle' && event.name==='page_restore' && event.attributes.persisted===true));
    assert.deepEqual(await first.evaluate(()=>({local:localStorage.length,session:sessionStorage.length})),{local:0,session:0});
  } finally { await f.close(); }
});


test('real Chromium session expiry retires old network callbacks before a new stream', async () => {
  const f = await fixture();
  try {
    const page = await f.open();
    await f.flush(page);
    const oldSession=f.batches[0].session;
    await page.evaluate(()=> { window.oldRequest=fetch('/slow').then(response=>response.text()); });
    await until(()=>f.slow.length===1);
    await page.evaluate(async()=> { window.wallAdvance=120000; app.addAction('expired-stream'); await app.flush(); window.wallAdvance=0; });
    f.slow[0].end('expired request');
    await page.evaluate(async()=> { await window.oldRequest; });
    assert.equal(await page.evaluate(()=>app.getStats().capturePaused),true);
    assert.equal(await page.evaluate(()=>app.getStats().queuedItems),0);
    await page.evaluate(()=>app.addAction('renewed-stream'));
    await page.waitForFunction(()=>window.fetch!==window.nativeFetch);
    await page.evaluate(async()=> { await fetch('/new'); await app.flush(); });
    const captured=events(f.batches.filter(batch=>batch.session!==oldSession));
    assert.ok(captured.some(event=>event.name==='renewed-stream'));
    assert.ok(!captured.some(event=>event.name==='expired-stream'));
    assert.equal(captured.filter(event=>event.kind==='network' && event.attributes.transport==='fetch').length,1);
  } finally { await f.close(); }
});


test('real Chromium invalid project retirement does not generate endless automatic sessions', async () => {
  const f = await fixture({rejectBootstrap:true,interval:10});
  try {
    const page=await f.open();
    await until(()=>f.bootstrapRequests===1);
    await page.waitForFunction(()=>app.getStats().capturePaused);
    await page.evaluate(async()=> { history.pushState({},'', '/cart'); await fetch('/new'); });
    await new Promise(resolve=>setTimeout(resolve,100));
    assert.equal(f.bootstrapRequests,1);
    assert.equal(await page.evaluate(()=>app.getStats().queuedItems),0);
    await page.evaluate(()=>app.addAction('explicit-resume'));
    await until(()=>f.bootstrapRequests===2);
    await page.waitForFunction(()=>app.getStats().capturePaused);
    await new Promise(resolve=>setTimeout(resolve,100));
    assert.equal(f.bootstrapRequests,2);
  } finally { await f.close(); }
});
