import assert from "node:assert/strict";
import { splitFunctionName, callGraph, collapseGroups, compareProfiles, mainChange, functionShares, groupOf, hideGroups, profileInsights, libraryOf, libraryShares, parentsOf, sandwich, type FlameData } from "./observabilityProfile.ts";

// total > main > work > { entry_SYSCALL > read, parse }, total > gc
const names = ["total", "main", "work", "entry_SYSCALL_64", "read", "parse", "gc"];
const data: FlameData = {
  names,
  total: 10,
  nodes: [
    { level: 0, start: 0, total: 10, self: 0, name: 0 },
    { level: 1, start: 0, total: 8, self: 0, name: 1 },
    { level: 1, start: 8, total: 2, self: 2, name: 6 },
    { level: 2, start: 0, total: 8, self: 1, name: 2 },
    { level: 3, start: 0, total: 4, self: 0, name: 3 },
    { level: 3, start: 4, total: 3, self: 3, name: 5 },
    { level: 4, start: 0, total: 4, self: 4, name: 4 },
  ],
};

assert.deepEqual(parentsOf(data.nodes), [-1, 0, 0, 1, 3, 3, 4], "parents are found across levels");

const shown = hideGroups(data, new Set(["Kernel"]));
assert.deepEqual(shown.nodes.map((n) => shown.names[n.name]), ["total", "main", "gc", "work", "parse"], "kernel frames and everything below them go");
assert.equal(functionShares(shown).find((f) => f.name === "work")?.self, 5, "kernel time stays on the caller as self");

const recursive: FlameData = { names: ["total", "walk"], total: 4, nodes: [
  { level: 0, start: 0, total: 4, self: 0, name: 0 }, { level: 1, start: 0, total: 4, self: 1, name: 1 }, { level: 2, start: 0, total: 3, self: 3, name: 1 },
] };
assert.equal(functionShares(recursive)[0].self, 4);
assert.equal(functionShares(recursive)[0].total, 4, "a recursive function counts its outermost call only");

const calls = sandwich(data, "work")!;
assert.equal(calls.callees.total, 8);
assert.deepEqual(calls.callees.nodes.map((n) => calls.callees.names[n.name]), ["work", "entry_SYSCALL_64", "parse", "read"], "callees merge under the function");
assert.deepEqual(calls.callers.nodes.map((n) => calls.callers.names[n.name]), ["work", "main"], "callers stop below the root");
assert.equal(sandwich(data, "absent"), null);

assert.equal(libraryOf("net/http.(*conn).serve"), "net/http");
assert.equal(libraryOf("github.com/a/b.Run"), "github.com/a/b");
assert.equal(libraryOf("runtime.mallocgc"), "runtime");
assert.equal(libraryOf("v8::internal::Parse"), "v8");
assert.equal(libraryOf("System.Threading.Semaphore.Release"), "System.Threading");
assert.equal(libraryOf("do_nanosleep"), "native");
assert.equal(libraryShares(functionShares(data))[0].name, "native");

// total > start_thread > uv_run > { handler > v8::Parse, memcpy }: uv_run stays because handler is below it.
const node: FlameData = { names: ["total", "start_thread", "uv_run", "handler", "v8::Parse", "memcpy"], total: 10, nodes: [
  { level: 0, start: 0, total: 10, self: 0, name: 0 },
  { level: 1, start: 0, total: 10, self: 0, name: 1 },
  { level: 2, start: 0, total: 10, self: 1, name: 2 },
  { level: 3, start: 0, total: 7, self: 2, name: 3 },
  { level: 3, start: 7, total: 2, self: 2, name: 5 },
  { level: 4, start: 0, total: 5, self: 5, name: 4 },
] };
const app = hideGroups(node, new Set(["Runtime", "Native"]));
assert.deepEqual(app.nodes.map((n) => app.names[n.name]), ["total", "start_thread", "uv_run", "handler"], "runtime frames above application code stay");
assert.equal(functionShares(app).find((f) => f.name === "handler")?.self, 7, "runtime time below a function counts as its own");
assert.equal(functionShares(app).find((f) => f.name === "uv_run")?.self, 3);

assert.equal(groupOf("System.Threading.Semaphore.Release"), "Standard Library");
assert.equal(groupOf("onStreamEnd"), "Application");
assert.equal(groupOf("v8::internal::Parse"), "Runtime");
assert.equal(groupOf("pthread_mutex_lock"), "Native");
assert.equal(groupOf("github.com/a/b.Run"), "github.com/a/b");

// total > System.A > System.B > { app, System.C }
const managed: FlameData = { names: ["total", "System.Threading.A", "System.Threading.B", "handler", "System.Threading.C"], total: 10, nodes: [
  { level: 0, start: 0, total: 10, self: 0, name: 0 },
  { level: 1, start: 0, total: 10, self: 1, name: 1 },
  { level: 2, start: 0, total: 9, self: 1, name: 2 },
  { level: 3, start: 0, total: 6, self: 6, name: 3 },
  { level: 3, start: 6, total: 2, self: 2, name: 4 },
] };
const folded = collapseGroups(managed, new Set());
assert.deepEqual(folded.nodes.map((n) => [folded.names[n.name], n.level, n.frames]), [["total", 0, 1], ["Standard Library", 1, 3], ["handler", 2, 1]], "a run of one group becomes one box");
assert.equal(folded.nodes[1].self, 4, "the box holds the frames' self time");
assert.equal(collapseGroups(managed, new Set(["Standard Library"])).nodes.length, 5, "an expanded group shows its frames");
assert.equal(collapseGroups(managed, "all"), managed);

const graph = callGraph(data, 10);
assert.deepEqual(graph.edges.find((e) => e.from === "work" && e.to === "parse"), { from: "work", to: "parse", value: 3, indirect: false });
assert.ok(!graph.nodes.some((n) => n.name === "total"));
assert.equal(callGraph(data, 2).nodes.length, 2);
assert.equal(callGraph(data, 2).edges.every((e) => e.from === "main" && e.to === "work"), true, "edges stay among kept functions");
const noisy: FlameData = { names: ["total", "other", "a", "tiny"], total: 1000, nodes: [
  { level: 0, start: 0, total: 1000, self: 0, name: 0 }, { level: 1, start: 0, total: 500, self: 500, name: 1 }, { level: 1, start: 500, total: 499, self: 499, name: 2 }, { level: 1, start: 999, total: 1, self: 1, name: 3 },
] };
assert.deepEqual(callGraph(noisy, 10).nodes.map((n) => n.name), ["a"], "merged frames and crumbs are no nodes");
const focused = callGraph(data, 10, "parse");
assert.ok(focused.nodes.some((n) => n.name === "work") && !focused.nodes.some((n) => n.name === "gc"), "focus keeps only callers and callees");
assert.deepEqual(splitFunctionName("gitlab.xdr.pan.local/xdr/de/scan.(*T).Run"), { short: "scan.(*T).Run", home: "gitlab.xdr.pan.local/xdr/de" });
assert.deepEqual(splitFunctionName("System.Threading.Tasks.Run"), { short: "Tasks.Run", home: "System/Threading" });
assert.deepEqual(splitFunctionName("do_futex"), { short: "do_futex", home: "" });

const rows = compareProfiles(data, 60, shown, 120);
assert.equal(rows.find((r) => r.name === "read")?.a, 4);
assert.equal(rows.find((r) => r.name === "read")?.b, 0);
assert.equal(rows.find((r) => r.name === "gc")?.b, 1, "per minute, so periods of different length compare");

const hot: FlameData = { names: ["total", "v8::internal::Scavenger::Run", "app"], total: 10, nodes: [
  { level: 0, start: 0, total: 10, self: 0, name: 0 }, { level: 1, start: 0, total: 3, self: 3, name: 1 }, { level: 1, start: 3, total: 7, self: 7, name: 2 },
] };
assert.deepEqual(profileInsights(hot, 30).map((i) => [i.key, i.severity]), [["starvation", "high"], ["gc", "high"]]);
assert.deepEqual(profileInsights(hot, 1).map((i) => i.key), ["gc"]);
assert.ok(profileInsights(hot, null, 2, 60, 60).some((i) => i.key === "regression"));

const change = (name: string, a: number, b: number) => ({ name, a, b, change: b - a });
assert.deepEqual(mainChange([change("tls", 10, 70), change("json", 50, 70), change("gc", 40, 30)]), { name: "tls", change: 60, share: 0.75 });
assert.deepEqual(mainChange([change("tls", 70, 10), change("json", 30, 40)]), { name: "tls", change: -60, share: 1 });
assert.equal(mainChange([change("tls", 100, 102)]), null, "too small a difference to explain");
assert.equal(mainChange([]), null);
