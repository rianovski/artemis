import test from 'node:test';
import assert from 'node:assert/strict';
import { LayoutShifts, Interactions, observeVitals } from '../dist/performance.js';

test('CLS uses maximum bounded session windows and ignores shifts following input', () => {
  const cls = new LayoutShifts();
  const add = (startTime, value, hadRecentInput = false) => cls.add({ startTime, value, hadRecentInput });
  add(0, 0.1); add(500, 0.2); add(600, 9, true);
  assert.ok(Math.abs(cls.value - 0.3) < 1e-10);
  add(1500, 0.15); // Exactly one second starts a new window.
  assert.ok(Math.abs(cls.value - 0.3) < 1e-10);
  for (const time of [2000, 2900, 3800, 4700, 5600]) add(time, 0.1);
  assert.ok(Math.abs(cls.value - 0.65) < 1e-10);
  add(6500, 0.2); // Exactly five seconds starts another window.
  assert.ok(Math.abs(cls.value - 0.65) < 1e-10);
  add(6600, NaN);
  assert.ok(Number.isFinite(cls.value));
});

test('INP keeps only ten numeric candidates and chooses estimated p98 by interaction count', () => {
  const inp = new Interactions();
  assert.equal(inp.value(), undefined);
  for (let i = 1; i <= 60; i++) inp.add({ interactionId: i * 7, duration: i * 10, target: 'SECRET_CANARY' });
  assert.equal(inp.retained, 10);
  assert.equal(inp.value(), 590);
  assert.equal(inp.value(100), 580);
  inp.add({ interactionId: 60 * 7, duration: 700 });
  assert.equal(inp.retained, 10);
  assert.equal(inp.value(1), 700);
  assert.ok(!JSON.stringify(inp).includes('SECRET_CANARY'));
});

function browser(supported = ['paint', 'layout-shift', 'largest-contentful-paint', 'event', 'first-input']) {
  const saved = new Map();
  const set = (name, value) => { saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name)); Object.defineProperty(globalThis, name, { configurable: true, value, writable: true }); };
  const window = new EventTarget();
  const document = Object.assign(new EventTarget(), { readyState: 'complete', visibilityState: 'visible' });
  const observers = [];
  const performance = { now: () => 1000, getEntriesByType: () => [{ responseStart: 123.5, activationStart: 0, type: 'navigate', name: 'SECRET_CANARY' }] };
  class Observer {
    static supportedEntryTypes = supported;
    disconnected = false;
    pending = [];
    constructor(callback) { this.callback = callback; observers.push(this); }
    observe(options) { this.options = options; }
    disconnect() { this.disconnected = true; }
    takeRecords() { return this.pending.splice(0); }
    emit(entries) { if (!this.disconnected) this.callback({ getEntries: () => entries }); }
  }
  set('window', window); set('document', document); set('performance', performance); set('PerformanceObserver', Observer);
  const emit = (type, entries) => observers.find(observer => observer.options.type === type)?.emit(entries);
  return { window, document, observers, emit, restore: () => {
    for (const [name, descriptor] of saved) if (descriptor) Object.defineProperty(globalThis, name, descriptor); else delete globalThis[name];
  } };
}

test('collector retains numbers, reports missing INP, drains on hide and disconnects on revocation', () => {
  const fixture = browser();
  try {
    const reports = [];
    const stop = observeVitals(report => reports.push(report));
    const forbid = () => { throw new Error('raw attribution accessed'); };
    fixture.emit('paint', [{ name: 'first-contentful-paint', startTime: 200 }]);
    fixture.emit('layout-shift', [{ startTime: 300, value: 0.15, hadRecentInput: false, get sources() { return forbid(); } }]);
    const lcp = fixture.observers.find(observer => observer.options.type === 'largest-contentful-paint');
    lcp.pending.push({ startTime: 450, get element() { return forbid(); }, get url() { return forbid(); } });
    fixture.document.visibilityState = 'hidden';
    fixture.document.dispatchEvent(new Event('visibilitychange'));
    const metric = name => reports.filter(report => report.name === name).at(-1).attributes;
    assert.equal(metric('TTFB').value, 123.5);
    assert.equal(metric('FCP').value, 200);
    assert.equal(metric('CLS').value, 0.15);
    assert.equal(metric('LCP').value, 450);
    assert.equal(metric('INP').available, false);
    assert.equal(metric('INP').reason, 'no_interaction');
    assert.equal('value' in metric('INP'), false);
    assert.ok(!JSON.stringify(reports).includes('SECRET_CANARY'));
    stop();
    assert.ok(fixture.observers.every(observer => observer.disconnected));
    const count = reports.length;
    fixture.emit('event', [{ interactionId: 7, duration: 999, startTime: 900 }]);
    fixture.document.dispatchEvent(new Event('visibilitychange'));
    assert.equal(reports.length, count);
  } finally { fixture.restore(); }
});

test('unsupported metrics emit explicit missing state instead of synthetic zeros', () => {
  const fixture = browser([]);
  try {
    const reports = [];
    const stop = observeVitals(report => reports.push(report));
    for (const name of ['FCP', 'LCP', 'INP', 'CLS']) {
      const attributes = reports.find(report => report.name === name).attributes;
      assert.equal(attributes.available, false);
      assert.equal(attributes.reason, 'unsupported');
      assert.equal('value' in attributes, false);
    }
    stop();
  } finally { fixture.restore(); }
});

test('prerender defers observers until activation and revocation removes the pending start', () => {
  const fixture = browser();
  try {
    fixture.document.prerendering = true;
    const stop = observeVitals(() => {});
    assert.equal(fixture.observers.length, 0);
    stop();
    fixture.document.prerendering = false;
    fixture.document.dispatchEvent(new Event('prerenderingchange'));
    assert.equal(fixture.observers.length, 0);
  } finally { fixture.restore(); }
});
