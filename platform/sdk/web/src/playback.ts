import { sanitizeReplayEvent, type ReplayEvent } from './replay-privacy.js';

export interface PlaybackChunk {
  /** Descriptor returned by the scoped private replay API. */
  chunk: { blob_id: string; batch_id: string; stream_id: string; epoch: number; codec: string; privacy_policy_version: number;
    first_sequence: number; last_sequence: number; checkpoint: boolean; checkpoint_sequence: number;
    gap_from_sequence: number | null; gap_reason: string | null; decoded_bytes: number; sha256: string };
  /** Exact decoded response bytes as UTF-8 text; the descriptor digest is verified before parsing. */
  body: string;
}
export interface PlaybackGap { start: number; end: number; reason: 'missing_chunk' | 'queue_limit' | 'background' | 'capture_restart' }
export interface PlaybackSegment { start: number; end: number; events: ReplayEvent[]; gapBefore: boolean }
export interface Playback { segments: PlaybackSegment[]; gaps: PlaybackGap[]; start: number; end: number; eventCount: number }
const id = (value: unknown) => typeof value === 'string' && /^[a-f0-9]{32}$/.test(value) && /[1-9a-f]/.test(value);
const integer = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) >= 0;
const object = (value: unknown): value is Record<string, unknown> => !!value && typeof value === 'object' && !Array.isArray(value);
const reasons = new Set(['queue_limit', 'background', 'capture_restart']);
const encode = new TextEncoder();

/** Build a bounded playback window; absent dependencies remain gaps until a new checkpoint. */
export async function preparePlayback(input: readonly PlaybackChunk[]): Promise<Playback> {
  if (!Array.isArray(input) || !input.length || input.length > 32) throw new TypeError('playback requires 1..32 chunks');
  let totalBytes = 0, eventCount = 0;
  const verified: { descriptor: PlaybackChunk['chunk']; events: ReplayEvent[]; startTime: number; endTime: number }[] = [];
  for (const candidate of input as readonly unknown[]) {
    if (!object(candidate) || !object(candidate.chunk)) throw new TypeError('invalid chunk descriptor');
    const item = candidate;
    const d = item.chunk as Record<string, unknown>;
    if (!object(d) || !id(d.blob_id) || !id(d.batch_id) || !id(d.stream_id) || !integer(d.epoch) || !integer(d.first_sequence)
      || !integer(d.last_sequence) || d.last_sequence < d.first_sequence || !integer(d.checkpoint_sequence) || d.checkpoint_sequence > d.first_sequence
      || typeof d.checkpoint !== 'boolean' || (d.checkpoint && d.checkpoint_sequence !== d.first_sequence)
      || d.codec !== 'rrweb@2.2.2' || d.privacy_policy_version !== 1 || typeof item.body !== 'string'
      || (typeof d.sha256 !== 'string' || !/^[a-f0-9]{64}$/.test(d.sha256)) || !integer(d.decoded_bytes) || d.decoded_bytes > 1_048_576
      || (d.gap_reason !== null && ((typeof d.gap_reason !== 'string' || !reasons.has(d.gap_reason)) || !d.checkpoint))
      || (d.gap_from_sequence !== null && (!integer(d.gap_from_sequence) || d.gap_from_sequence >= d.first_sequence || !d.checkpoint))) throw new TypeError('invalid chunk descriptor');
    if ((item.body as string).length > 1_048_576) throw new TypeError('playback byte limit');
    const bytes = encode.encode(item.body as string);
    totalBytes += bytes.byteLength;
    if (bytes.byteLength !== d.decoded_bytes || totalBytes > 8 * 1024 * 1024) throw new TypeError('playback byte limit');
    const digest = Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256', bytes)), b => b.toString(16).padStart(2, '0')).join('');
    if (digest !== d.sha256) throw new TypeError('replay digest mismatch');
    const batch: unknown = JSON.parse(item.body as string);
    if (!object(batch) || batch.schema_version !== 1 || !Array.isArray(batch.events) || !batch.events.length || batch.events.length > 512
      || batch.events.length !== d.last_sequence - d.first_sequence + 1) throw new TypeError('invalid replay envelope');
    for (const key of ['batch_id', 'stream_id', 'epoch', 'codec', 'privacy_policy_version', 'first_sequence', 'checkpoint', 'checkpoint_sequence', 'gap_reason'] as const) {
      if (batch[key] !== d[key]) throw new TypeError('replay descriptor mismatch');
    }
    eventCount += batch.events.length;
    if (eventCount > 4096) throw new TypeError('playback event limit');
    const events: ReplayEvent[] = [];
    let full = 0, meta = false;
    let previousTime: number | undefined;
    let startTime = 0, endTime = 0;
    for (const raw of batch.events) {
      if (!object(raw) || !integer(raw.timestamp) || raw.timestamp > 253_402_300_799_000 || !object(raw.data)) throw new TypeError('invalid replay event');
      if (previousTime !== undefined && raw.timestamp < previousTime) throw new TypeError('replay clock moved backwards');
      if (previousTime === undefined) startTime = raw.timestamp;
      previousTime = endTime = raw.timestamp;
      if ([0, 1].includes(raw.type as number)) continue;
      if (raw.type === 3 && raw.data.source === 0) {
        for (const key of ['texts', 'attributes', 'removes', 'adds']) {
          const list = raw.data[key];
          if (!Array.isArray(list) || list.some(value => !object(value)
            || (key === 'adds' ? !integer(value.parentId) || !(value.nextId === null || integer(value.nextId) || value.nextId === -1)
              : !integer(value.id) || (key === 'removes' && !integer(value.parentId))))) throw new TypeError('invalid replay mutation');
        }
      }
      const event = sanitizeReplayEvent(raw, () => null, true);
      if (!event) throw new TypeError('unsupported replay event');
      if (event.type === 2) {
        if (!meta) throw new TypeError('checkpoint viewport missing before snapshot');
        full++;
      }
      if (event.type === 4) meta = true;
      if ((event.type === 3 && d.checkpoint && full !== 1) || full > 1) throw new TypeError('invalid checkpoint ordering');
      if (event.type === 4 && ((event.data.width as number) <= 0 || (event.data.height as number) <= 0 || (event.data.width as number) > 8192 || (event.data.height as number) > 8192)) throw new TypeError('viewport limit');
      events.push(event);
    }
    if ((d.checkpoint ? 1 : 0) !== full) throw new TypeError('checkpoint declaration mismatch');
    verified.push({ descriptor: d as unknown as PlaybackChunk['chunk'], events, startTime, endTime });
  }
  verified.sort((a, b) => a.descriptor.first_sequence - b.descriptor.first_sequence);
  const first = verified[0]!.descriptor;
  const segments: PlaybackSegment[] = [], gaps: PlaybackGap[] = [];
  let expected = first.first_sequence;
  let checkpoint: number | undefined;
  let active: PlaybackSegment | undefined;
  let missing = !first.checkpoint;
  let previousTime: number | undefined;
  let missingStart: number | undefined = missing ? verified[0]!.startTime : undefined;
  const windowStart = verified[0]!.startTime;
  let nodes = new Map<number, PlaybackNode>();
  for (const { descriptor: d, events, startTime, endTime } of verified) {
    if (d.stream_id !== first.stream_id || d.epoch !== first.epoch) throw new TypeError('one replay stream/epoch per window');
    if (d.first_sequence < expected) throw new TypeError('overlapping replay chunks');
    if (previousTime !== undefined && startTime < previousTime) throw new TypeError('replay clock moved backwards');
    if (d.first_sequence > expected) {
      missingStart ??= active?.end ?? previousTime ?? startTime;
      missing = true; active = undefined;
    }
    previousTime = endTime;
    if (d.checkpoint) {
      const gapBefore = missing || d.gap_reason !== null || d.gap_from_sequence !== null;
      if (gapBefore) gaps.push({ start: missingStart ?? segments.at(-1)?.end ?? startTime, end: startTime, reason: (d.gap_reason as PlaybackGap['reason'] | null) ?? 'missing_chunk' });
      active = { start: startTime, end: endTime, events: [], gapBefore };
      segments.push(active); checkpoint = d.first_sequence; missing = false; missingStart = undefined;
    } else if (d.checkpoint_sequence !== checkpoint) {
      missingStart ??= active?.end ?? startTime;
      missing = true; active = undefined;
    }
    if (active && !missing) {
      for (const event of events) nodes = validateDependencies(event, nodes);
      active.events.push(...events); active.end = endTime;
    }
    expected = d.last_sequence + 1;
  }
  if (missing) gaps.push({ start: missingStart ?? windowStart, end: previousTime!, reason: 'missing_chunk' });
  if (!segments.length) throw new TypeError('no playable checkpoint');
  return { segments, gaps, start: windowStart, end: previousTime!, eventCount };
}

interface PlaybackNode { parent: number | null; children: Set<number> }
function validateDependencies(event: ReplayEvent, nodes: Map<number, PlaybackNode>): Map<number, PlaybackNode> {
  const requireNode = (id: unknown) => {
    if (typeof id !== 'number' || !nodes.has(id)) throw new TypeError('unknown replay node dependency');
  };
  const addTree = (raw: unknown, parent: number | null) => {
    if (!object(raw) || !integer(raw.id) || nodes.has(raw.id)) throw new TypeError('invalid replay node identity');
    nodes.set(raw.id, { parent, children: new Set() });
    if (parent !== null) nodes.get(parent)?.children.add(raw.id);
    if (Array.isArray(raw.childNodes)) for (const child of raw.childNodes) addTree(child, raw.id);
  };
  if (event.type === 2) {
    nodes = new Map(); addTree(event.data.node, null);
  } else if (event.type === 3 && event.data.source === 0) {
    const data = event.data as { removes: Record<string, unknown>[]; adds: Record<string, unknown>[]; texts: Record<string, unknown>[]; attributes: Record<string, unknown>[] };
    for (const remove of data.removes) {
      requireNode(remove.id); requireNode(remove.parentId);
      if (nodes.get(remove.id as number)?.parent !== remove.parentId) throw new TypeError('replay parent dependency mismatch');
      nodes.get(remove.parentId as number)!.children.delete(remove.id as number);
      const pending = [remove.id as number];
      while (pending.length) {
        const id = pending.pop()!;
        pending.push(...nodes.get(id)!.children);
        nodes.delete(id);
      }
    }
    const pending = [...data.adds];
    while (pending.length) {
      const index = pending.findIndex(add => nodes.has(add.parentId as number));
      if (index < 0) throw new TypeError('unknown replay node dependency');
      const add = pending.splice(index, 1)[0]!;
      addTree(add.node, add.parentId as number);
    }
    for (const add of data.adds) if (add.nextId !== null && add.nextId !== -1) {
      requireNode(add.nextId);
      if (nodes.get(add.nextId as number)?.parent !== add.parentId) throw new TypeError('replay sibling dependency mismatch');
    }
    for (const update of [...data.texts, ...data.attributes]) requireNode(update.id);
  }
  return nodes;
}
