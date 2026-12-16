import test from 'node:test';
import assert from 'node:assert/strict';
import {ArtemisRUM,type NativeBridge} from '../src/client.js';
import {animationFrames,errors,fetchMetadata,hermesRejections,jsStalls,navigation,uiTiming,type RejectionTrackingOptions} from '../src/adapters.js';

class Bridge implements NativeBridge {
  enabled=false; token='native-lease-000000000000000000000000'; calls:unknown[][]=[];
  nativeNetwork=false;
  pending: (()=>void)|undefined;
  state(){return Promise.resolve(JSON.stringify({enabled:this.enabled,lease:this.enabled?this.token:'',labels:['Home','tap','unhandled_exception','unhandled_rejection','/orders/{id}','timing'],metricKeys:['network.duration_ms','network.status','ui.frame_duration_ms','js.event_loop_delay_ms','js.frame_interval_max_ms'],traceHosts:['api.example'],nativeNetwork:this.nativeNetwork}));}
  async consent(enabled:boolean){this.calls.push(['consent',enabled]);this.enabled=enabled;this.token+='x';return this.state();}
  async resetAccount(){this.calls.push(['reset']);this.token+='y';return this.state();}
  async capture(...args:Parameters<NativeBridge['capture']>){this.calls.push(['capture',...args]);if(this.pending)await new Promise<void>(resolve=>{this.pending=resolve;});return true;}
  async flush(){this.calls.push(['flush']);return true;}
  async stats(){return '{"queued":0,"sent":1}';}
}
async function live(max=64){const native=new Bridge();const rum=await ArtemisRUM.connect(native,max);await rum.setConsent(true);return{native,rum};}

test('default-off privacy rejects unknown labels, secret keys, nonfinite values before bridge',async()=>{
 const native=new Bridge(),rum=await ArtemisRUM.connect(native);
 assert.equal(await rum.screen('Home'),false);assert.equal(native.calls.length,0);
 await rum.setConsent(true);
 assert.equal(await rum.error('SECRET_CANARY_password@example.invalid'),false);
 assert.equal(await rum.metric('timing','authorization.token',123),false);
 assert.equal(await rum.metric('timing','ui.frame_duration_ms',NaN),false);
 assert.equal(await rum.screen('Home'),true);
 assert.doesNotMatch(JSON.stringify(native.calls),/SECRET_CANARY|authorization/);
});

test('pending calls are bounded and preserve order; revoke fences queued callbacks',async()=>{
 const{native,rum}=await live(2);let release:()=>void=()=>{};
 const original=native.capture.bind(native);let first=true;
 native.capture=async(...args)=>{if(first){first=false;await new Promise<void>(resolve=>{release=resolve;});}return original(...args);};
 const one=rum.action('tap');await new Promise(setImmediate);const two=rum.screen('Home');
 assert.equal(await rum.action('tap'),false);assert.equal(rum.localStats.pending,2);
 const old=rum.captureLease();await rum.setConsent(false);await rum.setConsent(true);release();
 assert.equal(await one,true);assert.equal(await two,false);assert.equal(await rum.error('unhandled_exception',old),false);
 await rum.action('tap');await rum.flush();
 assert.equal(native.calls.filter(c=>c[0]==='capture').length,2);
 assert.equal(rum.localStats.pending,0);
});

test('navigation reads only static route name and detaches on consent revoke',async()=>{
 const{native,rum}=await live();let callback=()=>{};let stopped=0;
 const ref={getCurrentRoute:()=>({name:'Home',get params(){throw Error('SECRET_CANARY');}}),addListener:(_event:'state',cb:()=>void)=>{callback=cb;return()=>{stopped++;};}};
 navigation(rum,ref);callback();await rum.flush();
 assert.equal(native.calls.filter(c=>c[0]==='capture').length,1);
 await rum.setConsent(false);assert.equal(stopped,1);
});

test('error hooks chain application handler and never inspect messages by default',async()=>{
 const{native,rum}=await live();let forwarded:unknown;let current=(error:unknown)=>{forwarded=error;};let rejection:(event:unknown)=>void=()=>{};
 const previous=current;
 const runtime={ErrorUtils:{getGlobalHandler:()=>current,setGlobalHandler:(handler:typeof current)=>{current=handler;}},addEventListener:(_name:string,handler:typeof rejection)=>{rejection=handler;},removeEventListener:()=>{}};
 const fixture={get message(){throw Error('SECRET_CANARY');},get stack(){throw Error('SECRET_CANARY');}};
 const hook=errors(rum,runtime,{unhandled_exception:'unhandled_exception',unhandled_rejection:'unhandled_rejection'});
 current(fixture);rejection(fixture);await rum.flush();assert.equal(forwarded,fixture);
 assert.doesNotMatch(JSON.stringify(native.calls),/SECRET_CANARY|message|stack/);
 await rum.setConsent(false);assert.equal(current,previous);assert.equal(hook.exceptions,true);
});

test('fetch metadata preserves request identity/body/error and discards raw URL',async()=>{
 const{native,rum}=await live();const init:RequestInit={headers:{Authorization:'SECRET_CANARY'},body:'SECRET_CANARY',method:'POST'};
 const response=new Response('SECRET_CANARY_response',{status:201});let received:unknown[]=[];
 const original=(async(...args:unknown[])=>{received=args;return response;}) as typeof fetch;
 const wrapped=fetchMetadata(rum,original,()=>'/orders/{id}',()=>10);
 assert.equal(await wrapped('https://api.example/orders/user-secret?token=SECRET_CANARY',init),response);
 assert.equal(received[1],init);assert.equal(await response.text(),'SECRET_CANARY_response');await rum.flush();
 assert.doesNotMatch(JSON.stringify(native.calls),/SECRET_CANARY|user-secret|Authorization|https/);
 const failure=Error('SECRET_CANARY');const broken=fetchMetadata(rum,(async()=>{throw failure;}) as typeof fetch,()=>'/orders/{id}');
 await assert.rejects(broken('https://api.example'),e=>e===failure);
 await rum.setConsent(false);
});

test('account reset fences timing leases and native stats remain numeric',async()=>{
 const{rum}=await live();const lease=rum.captureLease();await rum.resetAccount();assert.equal(await uiTiming(rum,'timing',16,lease),false);
 assert.deepEqual(await rum.nativeStats(),{queued:0,sent:1});
});

test('JS timing rejects invalid cadence and tolerates missing or throwing clocks',async(t)=>{
 const{native,rum}=await live();let tick=()=>{},stopped=0;
 t.mock.method(globalThis,'setInterval',((callback:()=>void)=>{tick=callback;return {} as ReturnType<typeof setInterval>;}) as typeof setInterval);
 t.mock.method(globalThis,'clearInterval',()=>{stopped++;});
 for(const interval of [NaN,Infinity,-1,0,49,10001,50.5])assert.throws(()=>jsStalls(rum,'timing',interval));
 for(const threshold of [NaN,Infinity,-1,60001])assert.throws(()=>jsStalls(rum,'timing',100,threshold));
 let calls=0;const now=()=>{calls++;if(calls===1)throw Error('unavailable');return calls===2?NaN:calls===3?100:1000;};
 jsStalls(rum,'timing',100,200,now);assert.doesNotThrow(tick);tick();tick();await rum.flush();
 const captures=native.calls.filter(c=>c[0]==='capture');assert.equal(captures.length,1);assert.deepEqual(captures[0]?.at(-1),[800]);
 await rum.setConsent(false);assert.equal(stopped,1);tick();await rum.flush();assert.equal(native.calls.filter(c=>c[0]==='capture').length,1);
});

test('Hermes rejection tracker chains original options and restores them on account reset',async()=>{
 const{native,rum}=await live();let forwarded:unknown;let current:RejectionTrackingOptions;
 const previous:RejectionTrackingOptions={allRejections:false,onUnhandled:(_id,value)=>{forwarded=value;}};
 const runtime={enablePromiseRejectionTracker:(options:RejectionTrackingOptions)=>{current=options;}};
 const stop=hermesRejections(rum,runtime,previous,'unhandled_rejection');
 const privateValue={get message(){throw Error('SECRET_CANARY');},get stack(){throw Error('SECRET_CANARY');}};
 const captured=current!;assert.equal(captured.allRejections,true);captured.onUnhandled(1,privateValue);
 await rum.flush();assert.equal(forwarded,privateValue);assert.equal(native.calls.filter(c=>c[0]==='capture').length,1);
 assert.doesNotMatch(JSON.stringify(native.calls),/SECRET_CANARY|message|stack/);
 await rum.resetAccount();assert.equal(current!,previous);stop();assert.equal(current!,previous);
 captured.onUnhandled(2,privateValue);await rum.flush();assert.equal(native.calls.filter(c=>c[0]==='capture').length,1);
});

test('animation callback samples are measured, bounded, and stop at consent fence',async()=>{
 const{native,rum}=await live();let tick=(timestamp:number)=>{};let next=0,cancelled=0;
 const runtime={requestAnimationFrame:(callback:typeof tick)=>{tick=callback;return ++next;},cancelAnimationFrame:(handle:number)=>{cancelled=handle;}};
 for(const count of [1,601,NaN,2.5])assert.throws(()=>animationFrames(rum,runtime,'timing',count));
 animationFrames(rum,runtime,'timing',2);tick(0);tick(16);tick(49);await rum.flush();
 const calls=native.calls.filter(c=>c[0]==='capture');assert.equal(calls.length,1);assert.deepEqual(calls[0]?.at(-1),[33]);
 tick(NaN);tick(100);tick(120);await rum.setConsent(false);assert.equal(cancelled,next);
 const last=next;tick(200);assert.equal(next,last);await rum.flush();assert.equal(native.calls.filter(c=>c[0]==='capture').length,1);
});

test('Hermes semantic mapper is opt-in, allowlisted and cannot break the app tracker',async()=>{
 const{native,rum}=await live();let current:RejectionTrackingOptions;let forwarded=0;
 const previous:RejectionTrackingOptions={allRejections:false,onUnhandled:()=>{forwarded++;}};
 const runtime={enablePromiseRejectionTracker:(options:RejectionTrackingOptions)=>{current=options;}};
 const stop=hermesRejections(rum,runtime,previous,'unhandled_rejection',value=>{
   if(value===1)return 'unhandled_exception';
   if(value===2)return 'PRIVATE_SENTINEL';
   throw Error('PRIVATE_SENTINEL');
 });
 current!.onUnhandled(1,1);current!.onUnhandled(2,2);current!.onUnhandled(3,3);
 await rum.flush();assert.equal(forwarded,3);
 const captured=native.calls.filter(call=>call[0]==='capture');
 assert.deepEqual(captured.map(call=>call[3]),['unhandled_exception','unhandled_rejection']);
 assert.doesNotMatch(JSON.stringify(native.calls),/PRIVATE_SENTINEL/);
 stop();assert.equal(current!,previous);
});

test('native fetch routing requires host installation, approved route and a current lease',async()=>{
 const native=new Bridge();native.nativeNetwork=true;
 const rum=await ArtemisRUM.connect(native);await rum.setConsent(true);
 let received:RequestInit|undefined;const body='PRIVATE_BODY_SENTINEL';
 const original=(async(_input:RequestInfo|URL,init?:RequestInit)=>{received=init;return new Response('ok');}) as typeof fetch;
 const init={method:'POST',body,headers:{Authorization:'PRIVATE_HEADER_SENTINEL'}};
 await fetchMetadata(rum,original,()=>'/orders/{id}')('https://api.example/private',init);
 assert.notEqual(received,init);assert.equal(received?.body,body);
 assert.equal(new Headers(received?.headers).get('X-Artemis-RUM-Route'),'/orders/{id}');
 assert.equal(new Headers(received?.headers).get('Authorization'),'PRIVATE_HEADER_SENTINEL');
 assert.equal(new Headers(init.headers).has('X-Artemis-RUM-Route'),false);
 await rum.flush();assert.equal(native.calls.filter(c=>c[0]==='capture').length,0);
 await fetchMetadata(rum,original,()=>'/private-unapproved')('https://api.example',init);assert.equal(received,init);
 await rum.setConsent(false);
 await fetchMetadata(rum,original,()=>'/orders/{id}')('https://api.example',init);
 assert.equal(new Headers(received?.headers).get('X-Artemis-RUM-Route'),'/orders/{id}');
 assert.equal(new Headers(received?.headers).get('X-Artemis-RUM-Lease'),'');
 assert.doesNotMatch(JSON.stringify(native.calls),/PRIVATE_|https/);
});
