// Numeric aggregation follows GoogleChrome/web-vitals (Apache-2.0); see THIRD_PARTY_NOTICES.md.
// PerformanceEntry, Element, URL and attribution objects never enter retained state.
export type VitalName = 'CLS' | 'FCP' | 'INP' | 'LCP' | 'TTFB';
export interface VitalReport {
  name: VitalName;
  attributes: Record<string, string | number | boolean>;
}
interface Shift { startTime: number; value: number; hadRecentInput: boolean }
interface Interaction { interactionId: number; duration: number }

export class LayoutShifts {
  value = 0;
  private first = 0;
  private last = 0;
  private window = 0;
  add(entry: Shift): void {
    if (entry.hadRecentInput || !Number.isFinite(entry.value) || entry.value < 0) return;
    if (this.window && entry.startTime - this.last < 1000 && entry.startTime - this.first < 5000) {
      this.window += entry.value;
    } else {
      this.first = entry.startTime;
      this.window = entry.value;
    }
    this.last = entry.startTime;
    this.value = Math.max(this.value, this.window);
  }
}

export class Interactions {
  private candidates: { id: number; duration: number }[] = [];
  private minimum = Infinity;
  private maximum = 0;
  add(entry: Interaction): void {
    if (!entry.interactionId || !Number.isFinite(entry.duration) || entry.duration < 0) return;
    this.minimum = Math.min(this.minimum, entry.interactionId);
    this.maximum = Math.max(this.maximum, entry.interactionId);
    const current = this.candidates.find(candidate => candidate.id === entry.interactionId);
    if (current) current.duration = Math.max(current.duration, entry.duration);
    else if (this.candidates.length < 10 || entry.duration > this.candidates.at(-1)!.duration) {
      this.candidates.push({ id: entry.interactionId, duration: entry.duration });
    }
    this.candidates.sort((a, b) => b.duration - a.duration);
    this.candidates.length = Math.min(10, this.candidates.length);
  }
  value(nativeCount?: number): number | undefined {
    const count = nativeCount ?? (this.maximum ? (this.maximum - this.minimum) / 7 + 1 : 0);
    return this.candidates[Math.min(this.candidates.length - 1, Math.floor(count / 50))]?.duration;
  }
  get retained(): number { return this.candidates.length; }
}

const thresholds: Record<VitalName, readonly [number, number]> = {
  CLS: [0.1, 0.25], FCP: [1800, 3000], INP: [200, 500], LCP: [2500, 4000], TTFB: [800, 1800],
};
const names = Object.keys(thresholds) as VitalName[];
type Entry = PerformanceEntry & Partial<Shift & Interaction> & { responseStart?: number; activationStart?: number; type?: string };

/** Install only after consent; the returned disposer disconnects every observer and listener. */
export function observeVitals(report: (report: VitalReport) => void, options: { notBefore?: number; accountBoundary?: boolean } = {}): () => void {
  if (typeof window === 'undefined' || typeof document === 'undefined') return () => {};
  if (typeof PerformanceObserver === 'undefined') {
    for (const name of names) report({ name, attributes: { available: false, final: true, reason: 'unsupported', unit: name === 'CLS' ? 'score' : 'millisecond' } });
    return () => {};
  }
  if ((document as Document & { prerendering?: boolean }).prerendering) {
    let dispose = () => {};
    const activated = () => { document.removeEventListener('prerenderingchange', activated); dispose = observeVitals(report, options); };
    document.addEventListener('prerenderingchange', activated);
    return () => { document.removeEventListener('prerenderingchange', activated); dispose(); };
  }
  let active = true;
  const notBefore = Number.isFinite(options.notBefore) ? Math.max(0, options.notBefore ?? 0) : 0;
  let accountInterval = options.accountBoundary === true || notBefore > 0;
  let shifts = new LayoutShifts();
  let interactions = new Interactions();
  let navigation = 'navigate';
  let activation = 0;
  let restoredAt = 0;
  let countAtRestore = accountInterval ? ((performance as Performance & { interactionCount?: number }).interactionCount ?? 0) : 0;
  let lcpStopped = false;
  let firstHidden = document.visibilityState === 'hidden' ? 0 : Infinity;
  const values = new Map<VitalName, number>();
  const sent = new Map<VitalName, string>();
  const metricIds = new Map<VitalName, string>();
  const available = new Set<VitalName>();
  const observers: PerformanceObserver[] = [];
  const callbacks = new Map<PerformanceObserver, (entries: Entry[]) => void>();
  const listeners: (() => void)[] = [];
  const frames = new Set<number>();
  const nativeCount = () => (performance as Performance & { interactionCount?: number }).interactionCount;
  const nav = () => performance.getEntriesByType('navigation')[0] as Entry | undefined;
  const resetIds = () => {
    for (const name of names) {
      const bytes = new Uint32Array(4);
      crypto.getRandomValues(bytes);
      metricIds.set(name, Array.from(bytes, number => number.toString(16).padStart(8, '0')).join(''));
    }
  };
  resetIds();
  const firstNavigation = nav();
  activation = firstNavigation?.activationStart ?? 0;
  if (['navigate', 'reload', 'back_forward'].includes(firstNavigation?.type ?? '')) navigation = firstNavigation!.type!.replace('_', '-');
  if (accountInterval) navigation = 'account-interval';
  function publish(name: VitalName, final = false, reason = 'not_observed'): void {
    if (!active) return;
    if (accountInterval && ['TTFB', 'FCP', 'LCP'].includes(name)) reason = 'account_boundary';
    const value = values.get(name);
    const valid = value !== undefined && Number.isFinite(value) && value >= 0;
    const signature = `${value}:${final}:${reason}`;
    if (sent.get(name) === signature) return;
    sent.set(name, signature);
    const attributes: VitalReport['attributes'] = {
      available: valid, final, metric_id: metricIds.get(name)!, navigation_type: navigation,
      unit: name === 'CLS' ? 'score' : 'millisecond',
    };
    if (valid) {
      attributes.value = value;
      attributes.rating = value <= thresholds[name][0] ? 'good' : value <= thresholds[name][1] ? 'needs-improvement' : 'poor';
    } else attributes.reason = available.has(name) ? reason : 'unsupported';
    report({ name, attributes });
  }
  function observe(type: string, metrics: VitalName[], callback: (entries: Entry[]) => void, durationThreshold?: number): PerformanceObserver | undefined {
    if (!PerformanceObserver.supportedEntryTypes.includes(type)) return;
    try {
      const filtered = (entries: Entry[]) => callback(entries.filter(entry => entry.startTime >= notBefore));
      const observer = new PerformanceObserver(list => { if (active) filtered(list.getEntries() as Entry[]); });
      observer.observe({ type, buffered: true, ...(durationThreshold === undefined ? {} : { durationThreshold }) } as PerformanceObserverInit);
      observers.push(observer);
      callbacks.set(observer, filtered);
      metrics.forEach(name => available.add(name));
      return observer;
    } catch { /* Unsupported observer options leave the metric explicitly unavailable. */ }
  }
  function on(target: EventTarget, event: string, callback: EventListener, capture = false): void {
    target.addEventListener(event, callback, capture);
    listeners.push(() => target.removeEventListener(event, callback, capture));
  }
  function drain(): void {
    for (const observer of observers) callbacks.get(observer)?.(observer.takeRecords() as Entry[]);
  }
  function ttfb(): void {
    if (restoredAt) return;
    const entry = nav();
    if (accountInterval) {
      if (entry && typeof entry.responseStart === 'number') available.add('TTFB');
      publish('TTFB', true, 'account_boundary');
      return;
    }
    if (entry && typeof entry.responseStart === 'number') {
      available.add('TTFB');
      values.set('TTFB', Math.max(0, entry.responseStart - activation));
      publish('TTFB', true);
    }
  }
  function inp(): void {
    const native = nativeCount();
    const value = interactions.value(native === undefined ? undefined : Math.max(0, native - countAtRestore));
    if (value !== undefined) values.set('INP', value);
  }
  observe('paint', ['FCP'], entries => {
    if (accountInterval || restoredAt || values.has('FCP')) return;
    for (const entry of entries) if (entry.name === 'first-contentful-paint' && entry.startTime < firstHidden) {
      values.set('FCP', Math.max(0, entry.startTime - activation));
      if (available.has('CLS')) values.set('CLS', shifts.value);
      publish('FCP', true);
      break;
    }
  });
  observe('layout-shift', ['CLS'], entries => {
    for (const entry of entries) {
      if (entry.startTime < restoredAt || typeof entry.value !== 'number') continue;
      shifts.add({ startTime: entry.startTime, value: entry.value, hadRecentInput: entry.hadRecentInput === true });
    }
    if (accountInterval || values.has('FCP')) { values.set('CLS', shifts.value); publish('CLS'); }
  });
  const lcpObserver = observe('largest-contentful-paint', ['LCP'], entries => {
    if (accountInterval || lcpStopped || restoredAt) return;
    for (const entry of entries) if (entry.startTime < firstHidden) values.set('LCP', Math.max(0, entry.startTime - activation));
  });
  const processInteractions = (entries: Entry[]) => {
    for (const entry of entries) if (entry.startTime >= restoredAt && entry.interactionId) {
      interactions.add({ interactionId: entry.interactionId, duration: entry.duration });
    }
    inp();
    if (values.has('INP')) publish('INP');
  };
  observe('event', ['INP'], processInteractions, 0);
  observe('first-input', [], processInteractions);
  const stopLcp = () => { if (!lcpStopped) { drain(); lcpStopped = true; lcpObserver?.disconnect(); publish('LCP', true); } };
  on(window, 'keydown', stopLcp, true);
  on(window, 'pointerdown', stopLcp, true);
  function final(): void {
    drain();
    inp();
    for (const name of names) publish(name, true, name === 'INP' ? 'no_interaction' : 'not_observed');
  }
  on(document, 'visibilitychange', () => {
    if (document.visibilityState === 'hidden') {
      firstHidden = Math.min(firstHidden, performance.now());
      stopLcp();
      final();
    }
  }, true);
  on(window, 'pagehide', final, true);
  on(window, 'pageshow', event => {
    if (!(event as PageTransitionEvent).persisted) return;
    accountInterval = false;
    restoredAt = performance.now();
    countAtRestore = nativeCount() ?? 0;
    navigation = 'back-forward-cache';
    firstHidden = Infinity;
    shifts = new LayoutShifts();
    interactions = new Interactions();
    values.clear(); sent.clear(); resetIds();
    // A bfcache navigation has no network response, so TTFB is missing rather than a synthetic zero.
    publish('TTFB', true, 'no_network_navigation');
    const frame = requestAnimationFrame(() => {
      frames.delete(frame);
      const next = requestAnimationFrame(() => {
        frames.delete(next);
        if (!active) return;
        const elapsed = Math.max(0, performance.now() - restoredAt);
        values.set('FCP', elapsed); values.set('LCP', elapsed);
        if (available.has('CLS')) values.set('CLS', 0);
        publish('FCP', true); publish('LCP', true);
      });
      frames.add(next);
    });
    frames.add(frame);
  }, true);
  if (document.readyState === 'complete') ttfb();
  else on(window, 'load', ttfb, true);
  if (accountInterval) {
    publish('FCP', true, 'account_boundary');
    publish('LCP', true, 'account_boundary');
    if (available.has('CLS')) { values.set('CLS', 0); publish('CLS'); }
  }
  for (const name of names) if (!available.has(name) && name !== 'TTFB') publish(name, true);
  return () => {
    active = false;
    observers.forEach(observer => { observer.disconnect(); observer.takeRecords(); });
    listeners.forEach(remove => remove());
    frames.forEach(frame => cancelAnimationFrame(frame));
    callbacks.clear(); values.clear(); sent.clear(); metricIds.clear();
    shifts = new LayoutShifts(); interactions = new Interactions();
  };
}
