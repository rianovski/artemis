// What a queue's depth and rates mean in time: how long a message sent now
// waits, and whether the backlog grows or when it is gone.

/** Rates within this share of each other are the same: they are 5-minute averages. */
const STEADY = 0.05;

export type QueueTrend = "clear" | "steady" | "growing" | "draining" | "stopped";
export interface QueueOutlook {
  trend: QueueTrend;
  /** Seconds until a message sent now is read at the present rate; null when nothing reads. */
  wait: number | null;
  /** Messages a minute the backlog grows by; negative while it drains. */
  perMinute: number;
  /** Seconds until the backlog is gone; only while it drains. */
  clearIn: number | null;
}

/** Null when the depth or a rate is not known: no guess from half the numbers. */
export function queueOutlook(waiting: number | null, inRate: number | null, outRate: number | null): QueueOutlook | null {
  if (waiting === null || inRate === null || outRate === null) return null;
  const net = inRate - outRate;
  const perMinute = net * 60;
  if (outRate <= 0) return waiting > 0 || inRate > 0 ? { trend: "stopped", wait: null, perMinute, clearIn: null } : { trend: "clear", wait: 0, perMinute: 0, clearIn: null };
  const wait = waiting / outRate;
  // A few seconds of messages are always on their way.
  if (wait < 5) return { trend: "clear", wait, perMinute, clearIn: null };
  if (Math.abs(net) <= STEADY * Math.max(inRate, outRate)) return { trend: "steady", wait, perMinute, clearIn: null };
  return net > 0 ? { trend: "growing", wait, perMinute, clearIn: null } : { trend: "draining", wait, perMinute, clearIn: waiting / -net };
}
