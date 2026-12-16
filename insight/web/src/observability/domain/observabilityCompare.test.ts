import assert from "node:assert/strict";
import { bucketRange, cellOpacity, chartCompare, compareLabel, compareMode, delta, heatmapLayout, readCompare } from "./observabilityCompare.ts";

// The comparison choice falls back to the page's default for anything unknown.
assert.equal(readCompare("week", "none"), "week");
assert.equal(readCompare("month", "day"), "day");
assert.equal(readCompare(undefined, "none"), "none");
assert.equal(compareMode("none"), undefined);
assert.equal(compareMode("day"), "day");
assert.equal(compareLabel("week"), "previous week");
assert.equal(compareLabel("day"), "previous day");

// A chart is offered only the lines that have points.
const empty = { rps: null, error_pct: null, p95_ms: null, apdex: null };
const compare = { mode: "day" as const, offset: "1d" as const, requests: [{ name: "requests", points: [{ t: 1, v: 2 }] }], error_pct: [], latency: [{ name: "p95", points: [] }], current: empty, previous: empty };
assert.equal(chartCompare(compare, "requests")?.label, "previous day");
assert.equal(chartCompare(compare, "error_pct"), undefined);
assert.equal(chartCompare(compare, "latency"), undefined);
assert.equal(chartCompare(null, "requests"), undefined);

// A delta is red (worse) only when the change is for the worse.
assert.deepEqual(delta(12, 10, "higher"), { arrow: "▲", text: "20%", tone: "worse" });
assert.deepEqual(delta(8, 10, "higher"), { arrow: "▼", text: "20%", tone: "better" });
assert.equal(delta(0.8, 0.9, "lower")?.tone, "worse");
assert.equal(delta(0.95, 0.9, "lower")?.tone, "better");
assert.deepEqual(delta(20, 10, "neither"), { arrow: "▲", text: "100%", tone: "flat" });

// Under one percent is flat; a figure that was zero says so; nothing to compare gives nothing.
assert.deepEqual(delta(100.4, 100, "higher"), { arrow: "–", text: "0%", tone: "flat" });
assert.deepEqual(delta(5, 0, "higher"), { arrow: "▲", text: "from 0", tone: "worse" });
assert.equal(delta(5, 0, "neither")?.tone, "flat");
assert.equal(delta(0, 0, "higher")?.tone, "flat");
assert.equal(delta(null, 3, "higher"), null);
assert.equal(delta(3, undefined, "higher"), null);
assert.equal(delta(Number.NaN, 3, "higher"), null);
assert.equal(delta(10.55, 10, "higher")?.text, "5.5%");

// Heatmap geometry.
const h = { buckets_ms: [100, 500, null], step_s: 60, points: [{ t: 1, counts: [0, 4, 1] }, { t: 2, counts: [9, 0, 0] }] };
assert.deepEqual(heatmapLayout(h), { columns: 2, rows: 3, max: 9 });
assert.equal(cellOpacity(0, 9), 0);
assert.ok(Math.abs(cellOpacity(9, 9) - 1) < 1e-9);
assert.ok(cellOpacity(1, 9) > 0.12);
assert.ok(cellOpacity(4, 9) > cellOpacity(1, 9));
const f = (v: number) => `${v} ms`;
assert.equal(bucketRange(h.buckets_ms, 0, f), "≤ 100 ms");
assert.equal(bucketRange(h.buckets_ms, 1, f), "100 ms – 500 ms");
assert.equal(bucketRange(h.buckets_ms, 2, f), "> 500 ms");
