export interface NativeBridge {
  state(): Promise<string>;
  consent(enabled: boolean): Promise<string>;
  resetAccount(): Promise<string>;
  capture(lease: string, kind: string, label: string, keys: ReadonlyArray<string>, values: ReadonlyArray<number>): Promise<boolean>;
  flush(): Promise<boolean>;
  stats(): Promise<string>;
}
export type Policy = Readonly<{enabled: boolean; lease: string; labels: readonly string[]; metricKeys: readonly string[]; traceHosts: readonly string[]; nativeNetwork: boolean}>;
export type Lease = Readonly<{revision: number; native: string}>;
type Kind = 'view'|'action'|'error'|'network'|'vital'|'lifecycle'|'custom';
const labelPattern = /^[A-Za-z0-9_./:{} -]{1,128}$/;
const keyPattern = /^[A-Za-z0-9_.-]{1,64}$/;
const forbidden = /password|passwd|secret|token|cookie|authorization|clipboard|request\.body|response\.body/i;

function policy(raw: string): Policy {
  if (raw.length > 65536) throw new Error('Artemis policy bound');
  const value: unknown = JSON.parse(raw);
  if (!value || typeof value !== 'object') throw new Error('Artemis invalid policy');
  const p = value as Record<string, unknown>;
  const array = (key: string, limit: number, test: (v: string) => boolean): string[] => {
    const values = p[key];
    if (!Array.isArray(values) || values.length > limit || values.some(v => typeof v !== 'string' || !test(v))) throw new Error('Artemis invalid policy');
    return [...values];
  };
  if (typeof p.enabled !== 'boolean' || typeof p.nativeNetwork !== 'boolean' || typeof p.lease !== 'string' || !/^(|[a-zA-Z0-9-]{16,128})$/.test(p.lease)) throw new Error('Artemis invalid policy');
  return Object.freeze({enabled:p.enabled, lease:p.lease, labels:Object.freeze(array('labels',256,v=>labelPattern.test(v)&&!/[\r\n\u2028\u2029]/.test(v))), metricKeys:Object.freeze(array('metricKeys',32,v=>keyPattern.test(v)&&!/[\r\n\u2028\u2029]/.test(v)&&!forbidden.test(v))), traceHosts:Object.freeze(array('traceHosts',64,v=>/^[a-z0-9.-]{1,253}$/.test(v)&&!/[\r\n\u2028\u2029]/.test(v))), nativeNetwork:p.nativeNetwork});
}

/** Native owns all sessions, capabilities, sampling, persistence and transport. JS retains sanitized pending calls only. */
export class ArtemisRUM {
  private stateValue: Policy;
  private revision = 0;
  private tail: Promise<void> = Promise.resolve();
  private pending = 0;
  private dropped = 0;
  private resources = new Set<() => void>();
  private constructor(private readonly native: NativeBridge, initial: Policy, private readonly maxPending: number) { this.stateValue = initial; }
  static async connect(native: NativeBridge, maxPending = 64): Promise<ArtemisRUM> {
    if (!Number.isInteger(maxPending) || maxPending < 1 || maxPending > 256) throw new Error('Artemis pending bound');
    return new ArtemisRUM(native, policy(await native.state()), maxPending);
  }
  get enabled(): boolean { return this.stateValue.enabled; }
  get localStats(): Readonly<{pending:number; dropped:number}> { return {pending:this.pending,dropped:this.dropped}; }
  captureLease(): Lease|undefined { return this.enabled ? Object.freeze({revision:this.revision,native:this.stateValue.lease}) : undefined; }
  /** Only hosts with an installed native fetch adapter may advertise nativeNetwork. */
  get nativeNetwork():boolean { return this.stateValue.nativeNetwork; }
  nativeNetworkRoute(label:string):string|undefined {
    return this.stateValue.nativeNetwork&&this.stateValue.labels.includes(label)?label:undefined;
  }
  private live(lease: Lease|undefined): lease is Lease { return !!lease && this.enabled && lease.revision===this.revision && lease.native===this.stateValue.lease; }
  private fence(): number {
    this.revision++;
    this.stateValue = {...this.stateValue,enabled:false,lease:''};
    const old = [...this.resources]; this.resources.clear();
    for (const stop of old) { try { stop(); } catch { /* Optional producers cannot prevent revocation. */ } }
    return this.revision;
  }
  /** Local callbacks stop immediately; completion confirms native consent and its persistence barrier. */
  async setConsent(enabled: boolean): Promise<void> {
    const version = this.fence();
    const result = policy(await this.native.consent(enabled));
    if (this.revision===version) this.stateValue=result;
  }
  async resetAccount(): Promise<void> {
    const version=this.fence();
    const result=policy(await this.native.resetAccount());
    if (this.revision===version) this.stateValue=result;
  }
  async refresh(): Promise<void> {
    const version=this.revision;
    const result=policy(await this.native.state());
    if (version===this.revision) {
      if (result.lease!==this.stateValue.lease || !result.enabled) this.fence();
      this.stateValue=result;
    }
  }
  attach(stop:()=>void): ()=>void {
    if (!this.enabled || this.resources.size>=32) { stop(); return ()=>{}; }
    this.resources.add(stop);
    return ()=>{ this.resources.delete(stop); stop(); };
  }
  private enqueue(kind:Kind,label:string,metrics:Readonly<Record<string,number>>,lease:Lease|undefined):Promise<boolean> {
    if (!this.live(lease) || !this.stateValue.labels.includes(label)) return Promise.resolve(false);
    const entries=Object.entries(metrics);
    if (entries.length>32 || entries.some(([key,value])=>!keyPattern.test(key)||forbidden.test(key)||!this.stateValue.metricKeys.includes(key)||typeof value!=='number'||!Number.isFinite(value))) return Promise.resolve(false);
    if (this.pending>=this.maxPending) { this.dropped++; return Promise.resolve(false); }
    const keys=entries.map(([key])=>key), values=entries.map(([,value])=>value);
    this.pending++;
    const call=this.tail.then(async()=>{
      if (!this.live(lease)) return false;
      try { return await this.native.capture(lease.native,kind,label,keys,values); } catch { return false; }
    });
    this.tail=call.then(()=>{this.pending--;},()=>{this.pending--;});
    return call;
  }
  screen(label:string,lease=this.captureLease()):Promise<boolean> { return this.enqueue('view',label,{},lease); }
  action(label:string,lease=this.captureLease()):Promise<boolean> { return this.enqueue('action',label,{},lease); }
  /** A static error code only; default hooks never inspect message, stack, rejection value or user data. */
  error(label:string,lease=this.captureLease()):Promise<boolean> { return this.enqueue('error',label,{},lease); }
  metric(label:string,key:string,value:number,lease=this.captureLease()):Promise<boolean> { return this.enqueue('vital',label,{[key]:value},lease); }
  network(label:string,durationMs:number,status:number|undefined,lease=this.captureLease()):Promise<boolean> {
    if (this.stateValue.nativeNetwork || durationMs<0 || status!==undefined&&(!Number.isInteger(status)||status<100||status>599)) return Promise.resolve(false);
    return this.enqueue('network',label,{'network.duration_ms':durationMs,...status===undefined?{}:{'network.status':status}},lease);
  }
  async flush():Promise<boolean> { await this.tail; return this.native.flush(); }
  async nativeStats():Promise<Readonly<Record<string,number>>> {
    const raw=await this.native.stats(); if(raw.length>4096) throw new Error('Artemis stats bound');
    const value:unknown=JSON.parse(raw);
    if(!value||typeof value!=='object'||Array.isArray(value)||Object.values(value).some(n=>typeof n!=='number'||!Number.isFinite(n)||n<0))throw new Error('Artemis invalid stats');
    return Object.freeze(value as Record<string,number>);
  }
}
