// How far a page's loading has come, for the progress bar and each section's
// placeholder. A page is made of sections that load on their own; each one
// that waits for data is a "piece" from the moment its placeholder shows until
// its data replaces it. The pieces that start while others still load form one
// wave: the bar shows the wave's share done, so it moves each time a section
// lands instead of jumping from nothing to everything.
//
// The server says nothing about how far one read has come, so a piece still
// loading counts by time: against how long the same section took last time
// (kept per section in the browser), eased so it slows near the end and never
// reaches its share before the data does.

export type StorageLike = Pick<Storage, "getItem" | "setItem">;

/** The expected time of a section never seen before. */
export const DEFAULT_EXPECTED_MS = 1500;
/** A piece still loading counts at most this share of itself. */
const PIECE_CAP = 0.92;
/** Expected times kept, newest first. */
const MAX_KEYS = 120;
const STORE_KEY = "obs.load-times";

type Piece = { id: number; key: string; startedAt: number; expectedMs: number; doneAt: number | null };

export type LoadSnapshot = {
  /** Whether a wave is under way or just finished (the bar still shows 100%). */
  active: boolean;
  /** 0-100, never going back within a wave. */
  percent: number;
  done: number;
  total: number;
  /** When the wave started, to hide waves that end before anyone sees them. */
  startedAt: number;
};

/** The share of a piece done after elapsedMs when it is expected to take expectedMs. */
export function pieceShare(elapsedMs: number, expectedMs: number): number {
  if (elapsedMs <= 0) return 0;
  const t = elapsedMs / Math.max(100, expectedMs);
  // 1 - e^(-2t): about 86% of the cap at the expected time, then slower.
  return PIECE_CAP * (1 - Math.exp(-2 * t));
}

export class LoadProgress {
  private pieces: Piece[] = [];
  private nextId = 1;
  private expected = new Map<string, number>();
  private listeners = new Set<() => void>();
  private shown = 0;
  private waveStart = 0;
  private storage?: StorageLike;
  private now: () => number;

  constructor(options: { storage?: StorageLike; now?: () => number } = {}) {
    this.storage = options.storage;
    this.now = options.now ?? (() => Date.now());
    try {
      const raw = this.storage?.getItem(STORE_KEY);
      const parsed: unknown = raw ? JSON.parse(raw) : null;
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        for (const [key, ms] of Object.entries(parsed as Record<string, unknown>)) {
          if (typeof ms === "number" && Number.isFinite(ms) && ms > 0) this.expected.set(key, ms);
        }
      }
    } catch {
      // A broken store only loses the estimates.
    }
  }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  private emit() {
    for (const listener of this.listeners) listener();
  }

  /** How long key took last time, or the default. */
  expectedMs(key: string): number {
    return this.expected.get(key) ?? DEFAULT_EXPECTED_MS;
  }

  /** A section started waiting for data; returns its id for end. */
  begin(key: string): number {
    const now = this.now();
    // A finished wave is over once a new piece starts.
    if (this.pieces.length > 0 && this.pieces.every((p) => p.doneAt !== null)) this.pieces = [];
    if (this.pieces.length === 0) {
      this.waveStart = now;
      this.shown = 0;
    }
    const id = this.nextId++;
    this.pieces.push({ id, key, startedAt: now, expectedMs: this.expectedMs(key), doneAt: null });
    this.emit();
    return id;
  }

  /** The section's data arrived (or it went away). */
  end(id: number) {
    const piece = this.pieces.find((p) => p.id === id);
    if (!piece || piece.doneAt !== null) return;
    const now = this.now();
    piece.doneAt = now;
    this.learn(piece.key, now - piece.startedAt);
    this.emit();
  }

  private learn(key: string, tookMs: number) {
    if (tookMs < 30) return; // answered from memory: says nothing about the read
    const old = this.expected.get(key);
    // Lean towards the newest time but keep some of the old one.
    const next = old === undefined ? tookMs : Math.round(old * 0.4 + tookMs * 0.6);
    this.expected.delete(key);
    this.expected.set(key, next);
    while (this.expected.size > MAX_KEYS) this.expected.delete(this.expected.keys().next().value as string);
    try {
      this.storage?.setItem(STORE_KEY, JSON.stringify(Object.fromEntries(this.expected)));
    } catch {
      // Full or blocked storage only loses the estimates.
    }
  }

  /** The share of one piece, 0-100, for its own placeholder. */
  piecePercent(id: number): number {
    const piece = this.pieces.find((p) => p.id === id);
    if (!piece) return 0;
    if (piece.doneAt !== null) return 100;
    return Math.round(pieceShare(this.now() - piece.startedAt, piece.expectedMs) * 100);
  }

  snapshot(): LoadSnapshot {
    const total = this.pieces.length;
    if (total === 0) return { active: false, percent: 0, done: 0, total: 0, startedAt: 0 };
    const now = this.now();
    let done = 0;
    let share = 0;
    for (const p of this.pieces) {
      if (p.doneAt !== null) {
        done++;
        share += 1;
      } else {
        share += pieceShare(now - p.startedAt, p.expectedMs);
      }
    }
    const percent = done === total ? 100 : Math.min(99, (share / total) * 100);
    // A new piece joining the wave lowers the share; the bar does not go back.
    this.shown = Math.max(this.shown, percent);
    return { active: true, percent: Math.round(this.shown), done, total, startedAt: this.waveStart };
  }

  /** Forgets a finished wave, once the bar has shown it complete. */
  settle() {
    if (this.pieces.length > 0 && this.pieces.every((p) => p.doneAt !== null)) {
      this.pieces = [];
      this.shown = 0;
      this.emit();
    }
  }
}
