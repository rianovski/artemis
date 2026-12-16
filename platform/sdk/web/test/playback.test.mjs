import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { preparePlayback } from '../dist/playback.js';

const meta = timestamp => ({ type: 4, timestamp, data: { href: 'https://secret.invalid', width: 1024, height: 768 } });
const tree = { id: 1, type: 0, childNodes: [{ id: 2, type: 2, tagName: 'body', attributes: {}, childNodes: [] }] };
const snapshot = timestamp => ({ type: 2, timestamp, data: { node: structuredClone(tree), initialOffset: { top: 0, left: 0 } } });
const scroll = timestamp => ({ type: 3, timestamp, data: { source: 3, id: 2, x: 0, y: 10 } });
const mutation = (timestamp, data = {}) => ({ type: 3, timestamp, data: { source: 0, texts: [], attributes: [], removes: [], adds: [], ...data } });
const hash = body => createHash('sha256').update(body).digest('hex');
function chunk(sequence = 0, events = [meta(100), snapshot(101)], options = {}) {
  const batch = { schema_version: 1, codec: 'rrweb@2.2.2', privacy_policy_version: 1,
    stream_id: 'a'.repeat(32), epoch: 0, batch_id: sequence.toString(16).padStart(31, '0') + 'a',
    first_sequence: sequence, checkpoint: true, checkpoint_sequence: sequence, gap_reason: null, events, ...options };
  const body = JSON.stringify(batch);
  const { events: _, schema_version: __, ...descriptor } = batch;
  return { chunk: { ...descriptor, blob_id: 'b'.repeat(32), last_sequence: sequence + events.length - 1,
    gap_from_sequence: null, decoded_bytes: Buffer.byteLength(body), sha256: hash(body) }, body };
}
const delta = (sequence, timestamp, checkpoint = 0) => chunk(sequence, [scroll(timestamp)], { checkpoint: false, checkpoint_sequence: checkpoint });

 test('sorts chunks and replays only verified continuous dependencies', async () => {
  const playback = await preparePlayback([delta(2, 102), chunk()]);
  assert.equal(playback.segments.length, 1);
  assert.equal(playback.segments[0].events.length, 3);
  assert.deepEqual(playback.gaps, []);
  assert.deepEqual([playback.start, playback.end, playback.eventCount], [100, 102, 3]);
});

test('checks exact UTF-8 bytes and digest before parsing', async () => {
  const original = chunk();
  for (const body of [original.body + ' ', original.body.replace('1024', '1025')]) {
    await assert.rejects(preparePlayback([{ ...original, body }]), /byte limit|digest mismatch/);
  }
  const unicode = chunk(0, [meta(100), snapshot(101)], { note: 'é' });
  unicode.chunk.decoded_bytes = unicode.body.length;
  await assert.rejects(preparePlayback([unicode]), /byte limit/);
  const malformed = '{';
  await assert.rejects(preparePlayback([{ ...original, body: malformed, chunk: { ...original.chunk, decoded_bytes: 1, sha256: hash(malformed) } }]), SyntaxError);
});

test('rejects every mismatched envelope identity and sequencing field', async () => {
  const original = chunk();
  for (const [key, value] of Object.entries({ batch_id: 'c'.repeat(32), stream_id: 'd'.repeat(32), epoch: 1,
    codec: 'other', privacy_policy_version: 2, first_sequence: 1, checkpoint: false, checkpoint_sequence: 1, gap_reason: 'background' })) {
    await assert.rejects(preparePlayback([{ ...original, chunk: { ...original.chunk, [key]: value } }]), undefined, key);
  }
  await assert.rejects(preparePlayback([{ ...original, chunk: { ...original.chunk, last_sequence: 2 } }]), /envelope/);
});

test('rejects mixed stream, epoch, duplicate, and overlapping chunks', async () => {
  for (const options of [{ stream_id: 'c'.repeat(32) }, { epoch: 1 }]) {
    await assert.rejects(preparePlayback([chunk(), chunk(2, [meta(103), snapshot(104)], options)]), /stream\/epoch/);
  }
  await assert.rejects(preparePlayback([chunk(), chunk()]), /overlapping/);
  await assert.rejects(preparePlayback([chunk(), chunk(1, [meta(103), snapshot(104)])]), /overlapping/);
});

test('missing middle data never replays deltas until a new checkpoint', async () => {
  const playback = await preparePlayback([chunk(), delta(3, 105), chunk(4, [meta(110), snapshot(111)])]);
  assert.deepEqual(playback.segments.map(segment => segment.events.length), [2, 2]);
  assert.deepEqual(playback.gaps, [{ start: 101, end: 110, reason: 'missing_chunk' }]);
  assert.equal(playback.segments[1].gapBefore, true);
});

test('initial and trailing orphaned dependencies stay visible as missing data', async () => {
  const initial = await preparePlayback([delta(3, 90), chunk(4)]);
  assert.equal(initial.start, 90);
  assert.deepEqual(initial.gaps, [{ start: 90, end: 100, reason: 'missing_chunk' }]);
  const trailing = await preparePlayback([chunk(), delta(3, 120)]);
  assert.equal(trailing.end, 120);
  assert.deepEqual(trailing.gaps, [{ start: 101, end: 120, reason: 'missing_chunk' }]);
  await assert.rejects(preparePlayback([delta(3, 120)]), /no playable checkpoint/);
});

test('checkpoint reference changes break dependencies even without sequence loss', async () => {
  const playback = await preparePlayback([chunk(), delta(2, 105, 1), delta(3, 106)]);
  assert.equal(playback.segments[0].events.length, 2);
  assert.deepEqual(playback.gaps, [{ start: 101, end: 106, reason: 'missing_chunk' }]);
});

test('explicit capture discontinuities create gaps between adjacent checkpoints', async () => {
  for (const reason of ['queue_limit', 'background', 'capture_restart']) {
    const playback = await preparePlayback([chunk(), chunk(2, [meta(110), snapshot(111)], { gap_reason: reason })]);
    assert.deepEqual(playback.gaps, [{ start: 101, end: 110, reason }]);
  }
  const next = chunk(4, [meta(110), snapshot(111)]);
  next.chunk.gap_from_sequence = 2;
  assert.equal((await preparePlayback([chunk(), next])).gaps[0].reason, 'missing_chunk');
});

test('rejects regressions inside chunks, across chunks and ignored lifecycle events', async () => {
  for (const events of [[meta(100), snapshot(99)], [meta(100), snapshot(101), { type: 0, timestamp: 99, data: {} }]]) {
    await assert.rejects(preparePlayback([chunk(0, events)]), /clock moved backwards/);
  }
  await assert.rejects(preparePlayback([chunk(), delta(2, 99)]), /clock moved backwards/);
});

test('requires ordered viewport and exactly one full snapshot per checkpoint', async () => {
  for (const events of [[snapshot(100)], [snapshot(100), meta(101)], [meta(100), scroll(101), snapshot(102)], [meta(100), snapshot(101), snapshot(102)]]) {
    await assert.rejects(preparePlayback([chunk(0, events)]), /checkpoint/);
  }
  await assert.rejects(preparePlayback([chunk(0, [meta(100), snapshot(101)], { checkpoint: false })]), /checkpoint/);
  await assert.rejects(preparePlayback([chunk(0, [{ ...meta(100), data: { width: 0, height: 100 } }, snapshot(101)])]), /viewport/);
});

test('rejects malformed chunk values and unsupported replay events', async () => {
  for (const input of [null, [], Array(33).fill(chunk()), [null], [{ chunk: null }], [chunk(0, [{ type: 6, timestamp: 100, data: {} }])]]) {
    await assert.rejects(preparePlayback(input));
  }
  const invalid = chunk(); invalid.chunk.gap_from_sequence = 0;
  await assert.rejects(preparePlayback([invalid]), /descriptor/);
});

test('bounds total event count and envelope event count', async () => {
  const chunks = Array.from({ length: 9 }, (_, index) => chunk(index * 512,
    [meta(index * 1000), snapshot(index * 1000 + 1), ...Array.from({ length: 510 }, () => scroll(index * 1000 + 2))]));
  await assert.rejects(preparePlayback(chunks), /event limit/);
  await assert.rejects(preparePlayback([chunk(0, [meta(0), snapshot(1), ...Array(511).fill(scroll(2))])]), /envelope/);
});

test('bounds single chunk bytes before hashing and cumulative decoded bytes', async () => {
  const oversized = chunk(); oversized.body = ' '.repeat(1_048_577); oversized.chunk.decoded_bytes = oversized.body.length;
  await assert.rejects(preparePlayback([oversized]), /descriptor|byte limit/);
  const chunks = Array.from({ length: 9 }, (_, index) => chunk(index * 2,
    [meta(index * 10), snapshot(index * 10 + 1)], { padding: 'x'.repeat(950_000) }));
  await assert.rejects(preparePlayback(chunks), /byte limit/);
});

test('re-sanitizes hostile persisted snapshots, attributes, scripts, URLs, text and inputs', async () => {
  const full = snapshot(101);
  full.data.node.childNodes[0].childNodes = [
    { id: 3, type: 2, tagName: 'script', attributes: { src: 'https://evil.invalid', onclick: 'alert(1)', style: 'display:block;background-color:url(https://evil.invalid);width:123px' }, childNodes: [{ id: 4, type: 3, textContent: 'secret' }] },
    { id: 5, type: 2, tagName: 'input', attributes: { type: 'password', value: 'secret', name: 'secret' }, childNodes: [] },
  ];
  const playback = await preparePlayback([chunk(0, [meta(100), full])]);
  const serialized = JSON.stringify(playback.segments[0].events);
  assert.doesNotMatch(serialized, /secret|evil|onclick|password|https:|script/);
  assert.match(serialized, /display:block;width:123px/);
  assert.match(serialized, /about:blank/);
  assert.match(serialized, /\*\*\*\*\*\*/);
});

test('rejects mutations against unknown node, parent, sibling and duplicate identities', async () => {
  for (const data of [
    { texts: [{ id: 99, value: 'secret' }] },
    { attributes: [{ id: 99, attributes: {} }] },
    { removes: [{ id: 2, parentId: 99 }] },
    { adds: [{ parentId: 99, nextId: null, node: { id: 3, type: 3, textContent: 'secret' } }] },
    { adds: [{ parentId: 2, nextId: 99, node: { id: 3, type: 3, textContent: 'secret' } }] },
    { adds: [{ parentId: 2, nextId: null, node: { id: 2, type: 3, textContent: 'secret' } }] },
    { texts: [{ id: '2', value: 'secret' }] },
  ]) await assert.rejects(preparePlayback([chunk(0, [meta(100), snapshot(101), mutation(102, data)])]), /dependency|identity|mutation/);
});

test('supports reordered adds with parent and next sibling in the same mutation', async () => {
  const node = id => ({ id, type: 2, tagName: 'div', attributes: {}, childNodes: [] });
  const playback = await preparePlayback([chunk(0, [meta(100), snapshot(101), mutation(102, { adds: [
    { parentId: 3, nextId: 5, node: node(4) }, { parentId: 2, nextId: null, node: node(3) }, { parentId: 3, nextId: null, node: node(5) },
  ] }), mutation(103, { texts: [{ id: 4, value: 'secret' }] }), mutation(104, { removes: [{ id: 3, parentId: 2 }] })])]);
  assert.equal(playback.segments[0].events.length, 5);
});
