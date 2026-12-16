import {ArtemisRUM, type Lease} from './client';

export interface NavigationRef {getCurrentRoute():{name:string}|undefined; addListener(event:'state',callback:()=>void):()=>void;}
/** Uses only route.name, never route params, paths or titles. Navigation is explicitly installed once. */
export function navigation(rum:ArtemisRUM,ref:NavigationRef):()=>void {
  if(!rum.enabled)return()=>{};
  const lease=rum.captureLease();
  let previous:string|undefined;
  const update=()=>{const name=ref.getCurrentRoute()?.name;if(name&&name!==previous){previous=name;void rum.screen(name,lease);}};
  const stop=ref.addListener('state',update); update(); return rum.attach(stop);
}

export type ErrorSource = 'unhandled_exception'|'unhandled_rejection';
export interface RejectionTrackingOptions {
  allRejections: boolean;
  onUnhandled(id:number,value:unknown):void;
  onHandled?(id:number):void;
}
export interface HermesRejectionRuntime {
  enablePromiseRejectionTracker(options:RejectionTrackingOptions):void;
}
/** Hermes release builds do not install RN's development-only rejection tracker.
 * The host supplies its existing options because Hermes exposes no tracker getter.
 */
export function hermesRejections(rum:ArtemisRUM,runtime:HermesRejectionRuntime,previous:RejectionTrackingOptions,code:string,approvedMapper?:(value:unknown)=>string|undefined):()=>void {
  if(!rum.enabled)return()=>{};
  const lease=rum.captureLease();
  const options:RejectionTrackingOptions={
    ...previous,allRejections:true,
    onUnhandled(id,value){
      let label=code;
      if(approvedMapper)try{label=approvedMapper(value)??code;}catch{/* Keep generic static code. */}
      try{void rum.error(label,lease);}finally{previous.onUnhandled(id,value);}
    },
  };
  runtime.enablePromiseRejectionTracker(options);
  let stopped=false;
  return rum.attach(()=>{if(!stopped){stopped=true;runtime.enablePromiseRejectionTracker(previous);}});
}
export interface ErrorRuntime {
  ErrorUtils?:{getGlobalHandler():((error:unknown,fatal?:boolean)=>void)|undefined;setGlobalHandler(handler:(error:unknown,fatal?:boolean)=>void):void};
  addEventListener?:(name:string,handler:(event:unknown)=>void)=>void;
  removeEventListener?:(name:string,handler:(event:unknown)=>void)=>void;
}
/** Opt-in and chained. The approved mapper can return only a native-allowlisted static code. */
export function errors(rum:ArtemisRUM,runtime:ErrorRuntime,codes:Readonly<Record<ErrorSource,string>>,approvedMapper?:(error:unknown,source:ErrorSource)=>string|undefined):{stop:()=>void;exceptions:boolean;rejections:boolean} {
  if(!rum.enabled)return{stop:()=>{},exceptions:false,rejections:false};
  const lease=rum.captureLease();
  const report=(value:unknown,source:ErrorSource)=>{
    let code=codes[source];
    if(approvedMapper)try{code=approvedMapper(value,source)??code;}catch{/* Keep generic static code. */}
    void rum.error(code,lease);
  };
  const previous=runtime.ErrorUtils?.getGlobalHandler();
  const exception=(error:unknown,fatal?:boolean)=>{try{report(error,'unhandled_exception');}finally{previous?.(error,fatal);}};
  const hasExceptions=!!runtime.ErrorUtils&&typeof previous==='function';
  if(hasExceptions)runtime.ErrorUtils!.setGlobalHandler(exception);
  const rejection=(event:unknown)=>report(event,'unhandled_rejection');
  const hasRejections=typeof runtime.addEventListener==='function'&&typeof runtime.removeEventListener==='function';
  if(hasRejections)runtime.addEventListener!('unhandledrejection',rejection);
  const stop=rum.attach(()=>{
    if(runtime.ErrorUtils?.getGlobalHandler()===exception&&previous)runtime.ErrorUtils.setGlobalHandler(previous);
    if(hasRejections)runtime.removeEventListener!('unhandledrejection',rejection);
  });
  return{stop,exceptions:hasExceptions,rejections:hasRejections};
}

/** Wrap an explicitly provided fetch. It never consumes a body or forwards URL/header/body over the bridge. */
export function fetchMetadata(rum:ArtemisRUM,original:typeof fetch,route:(input:RequestInfo|URL)=>string|undefined,now=()=>performance.now()):typeof fetch {
  return (async(input:RequestInfo|URL,init?:RequestInit)=>{
    const lease=rum.captureLease();let label:string|undefined;
    try{label=lease||rum.nativeNetwork?route(input):undefined;}catch{/* Resolver failure cannot break networking. */}
    const stamp=()=>{try{const n=now();return Number.isFinite(n)?n:undefined;}catch{return undefined;}};
    let nativeInit=init;
    const nativeRoute=label?rum.nativeNetworkRoute(label):undefined;
    if(nativeRoute)try{
      const headers=new Headers(init?.headers??(typeof Request!=='undefined'&&input instanceof Request?input.headers:undefined));
      if(!headers.has('X-Artemis-RUM-Route')&&!headers.has('X-Artemis-RUM-Lease')){
        headers.set('X-Artemis-RUM-Route',nativeRoute);headers.set('X-Artemis-RUM-Lease',lease?.native??'');nativeInit={...init,headers};
      }
    }catch{/* Instrumentation cannot prevent the original request. */}
    const start=stamp();let status:number|undefined;
    try{const response=await original(input,nativeInit);status=response.status>=100&&response.status<=599?response.status:undefined;return response;}
    finally{const end=stamp();if(label&&start!==undefined&&end!==undefined)void rum.network(label,Math.max(0,end-start),status,lease);}
  }) as typeof fetch;
}

/** JS event-loop delay, not an OS-confirmed ANR or UI-thread duration. No global timer modification. */
export function jsStalls(rum:ArtemisRUM,label:string,intervalMs=100,thresholdMs=200,now=()=>performance.now()):()=>void {
  if(!rum.enabled)return()=>{};
  if(!Number.isInteger(intervalMs)||intervalMs<50||intervalMs>10000||!Number.isFinite(thresholdMs)||thresholdMs<intervalMs||thresholdMs>60000)throw new Error('Artemis timing bounds');
  const stamp=()=>{try{const value=now();return Number.isFinite(value)?value:undefined;}catch{return undefined;}};
  const initial=stamp();let expected=initial===undefined?undefined:initial+intervalMs;const lease=rum.captureLease();
  const timer=setInterval(()=>{
    const current=stamp();
    if(current===undefined){expected=undefined;return;}
    const lag=expected===undefined?0:Math.max(0,current-expected);expected=current+intervalMs;
    if(lag>=thresholdMs)void rum.metric(label,'js.event_loop_delay_ms',lag,lease);
  },intervalMs);
  return rum.attach(()=>clearInterval(timer));
}
/** Accept a numeric duration supplied by an explicitly selected UI/native timing source. */
export function uiTiming(rum:ArtemisRUM,label:string,durationMs:number,lease:Lease|undefined=rum.captureLease()):Promise<boolean> {
  return durationMs>=0?rum.metric(label,'ui.frame_duration_ms',durationMs,lease):Promise.resolve(false);
}

export interface AnimationFrameRuntime {
  requestAnimationFrame(callback:(timestamp:number)=>void):number;
  cancelAnimationFrame(handle:number):void;
}
/** Measures JS animation callback intervals. This does not measure native rendering or GPU work. */
export function animationFrames(rum:ArtemisRUM,runtime:AnimationFrameRuntime,label:string,sampleCount=120):()=>void {
  if(!rum.enabled)return()=>{};
  if(!Number.isInteger(sampleCount)||sampleCount<2||sampleCount>600)throw new Error('Artemis frame sample bound');
  const lease=rum.captureLease();let last:number|undefined,maximum=0,count=0,stopped=false;
  const tick=(timestamp:number)=>{
    if(stopped)return;
    if(Number.isFinite(timestamp)){
      if(last!==undefined&&timestamp>=last){maximum=Math.max(maximum,timestamp-last);count++;}
      last=timestamp;
      if(count===sampleCount){void rum.metric(label,'js.frame_interval_max_ms',maximum,lease);count=0;maximum=0;}
    }else last=undefined;
    handle=runtime.requestAnimationFrame(tick);
  };
  let handle=runtime.requestAnimationFrame(tick);
  return rum.attach(()=>{stopped=true;runtime.cancelAnimationFrame(handle);});
}
