import test from 'node:test';
import assert from 'node:assert/strict';
import { createRum } from '../dist/index.js';
import { observeVitals } from '../dist/performance.js';

test('account reset aborts delivery, keeps consent and ignores a stale successful receipt', async()=> {
  const calls=[];
  let release;
  let oldSignal;
  let first=true;
  const client=createRum({endpoint:'https://rum.example',projectKey:'a'.repeat(43),application:'fixture',release:'1',buildId:'1',flushIntervalMs:0,transport:async(url,init)=> {
    const body=JSON.parse(init.body);
    calls.push({url,init,body});
    if (url.endsWith('/sessions')) return Response.json({session_id:init.headers['x-artemis-session-id'],ingest_token:init.headers.authorization.slice(7),expires_at_ms:Date.now()+60000},{status:201});
    const receipt=()=>Response.json({batch_id:body.batch_id,first_sequence:body.first_sequence,last_sequence:body.first_sequence+body.events.length-1,duplicate:false});
    if (first) { first=false; oldSignal=init.signal; return new Promise(resolve=> { release=()=>resolve(receipt()); }); }
    return receipt();
  }});
  client.setConsent({rum:true,replay:false});
  client.addAction('old');
  const oldFlush=client.flush();
  while(!release) await new Promise(resolve=>setImmediate(resolve));
  client.resetAccount();
  assert.equal(oldSignal.aborted,true);
  assert.equal(client.getStats().queuedItems,0);
  client.addAction('new');
  await client.flush();
  release();
  await oldFlush;
  assert.equal(client.getStats().sent,1);
  assert.equal(client.getStats().queuedItems,0);
  const bootstraps=calls.filter(call=>call.url.endsWith('/sessions'));
  const batches=calls.filter(call=>call.url.endsWith('/events'));
  assert.equal(bootstraps.length,2);
  assert.notEqual(bootstraps[0].init.headers.authorization,bootstraps[1].init.headers.authorization);
  assert.notEqual(batches[0].body.stream_id,batches[1].body.stream_id);
  assert.equal(batches[1].body.first_sequence,0);
  assert.deepEqual(batches[1].body.events.map(event=>event.name),['new']);
  client.setConsent({rum:false,replay:false});
  client.resetAccount();
  client.addAction('still-revoked');
  await client.flush();
  assert.equal(calls.length,4);
  client.destroy();
});

test('account interval metrics reject buffered pre-boundary shifts and interactions',()=> {
  const saved=new Map();
  const install=(key,value)=> { saved.set(key,Object.getOwnPropertyDescriptor(globalThis,key)); Object.defineProperty(globalThis,key,{configurable:true,value}); };
  const window=new EventTarget();
  const document=Object.assign(new EventTarget(),{readyState:'complete',visibilityState:'visible'});
  const observers=[];
  class Observer {
    static supportedEntryTypes=['paint','layout-shift','largest-contentful-paint','event','first-input'];
    constructor(callback) { this.callback=callback; observers.push(this); }
    observe(options) { this.type=options.type; }
    disconnect() {}
    takeRecords() { return []; }
    emit(entries) { this.callback({getEntries:()=>entries}); }
  }
  install('window',window); install('document',document); install('PerformanceObserver',Observer);
  install('performance',{now:()=>1000,getEntriesByType:()=>[{responseStart:25,type:'navigate',activationStart:0}]});
  try {
    const reports=[];
    const stop=observeVitals(report=>reports.push(report),{notBefore:500});
    const emit=(type,entries)=>observers.find(observer=>observer.type===type).emit(entries);
    emit('paint',[{name:'first-contentful-paint',startTime:100}]);
    emit('largest-contentful-paint',[{startTime:200}]);
    emit('layout-shift',[{startTime:100,value:0.9},{startTime:600,value:0.2}]);
    emit('event',[{startTime:100,interactionId:7,duration:999},{startTime:600,interactionId:14,duration:200}]);
    for (const name of ['TTFB','FCP','LCP']) {
      const values=reports.filter(report=>report.name===name);
      assert.ok(values.length);
      assert.ok(values.every(report=>report.attributes.available===false && report.attributes.reason==='account_boundary' && !('value' in report.attributes)));
    }
    assert.equal(reports.filter(report=>report.name==='CLS').at(-1).attributes.value,0.2);
    assert.equal(reports.filter(report=>report.name==='INP').at(-1).attributes.value,200);
    stop();
  } finally {
    for(const [key,descriptor] of saved) { if(descriptor) Object.defineProperty(globalThis,key,descriptor); else delete globalThis[key]; }
  }
});
