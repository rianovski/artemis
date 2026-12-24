import type { ObsFlameNode } from "../api/observability.ts";

// Profile analysis on the page: everything here works on the flame graph's
// boxes, so hiding kernel frames changes the numbers and the picture together.

/** A box; frames > 1 means it stands for that many collapsed frames of one group. */
export type FlameBox = ObsFlameNode & { frames?: number; group?: string };
export interface FlameData { names: string[]; nodes: FlameBox[]; total: number }
export interface FunctionShare { name: string; self: number; total: number; library: string }
export interface LibraryShare { name: string; self: number; functions: number }

/** Each node's parent index; nodes come level by level, each level left to right. */
export function parentsOf(nodes: FlameBox[]): number[] {
  const parents = new Array<number>(nodes.length).fill(-1);
  let cursor = 0;
  for (let i = 0; i < nodes.length; i++) {
    const node = nodes[i];
    while (cursor < i && (nodes[cursor].level < node.level - 1 || (nodes[cursor].level === node.level - 1 && nodes[cursor].start + nodes[cursor].total <= node.start))) cursor++;
    if (cursor < i && nodes[cursor].level === node.level - 1 && nodes[cursor].start <= node.start) parents[i] = cursor;
  }
  return parents;
}

/** Everything below these frames runs in the kernel. */
const KERNEL_ENTRY = /^(entry_SYSCALL|do_syscall_|asm_|ret_from_fork|__x64_sys_|__arm64_sys_|el0_)/;
const RUNTIME = /^(V8::|v8::|node::|uv_|uv__|<anonymous>$|_Py|Py[A-Z]|Interpreter)/;
const NATIVE = /^(__|_dl_|_start$|start_thread$|clone3?$|std::|pthread_|mem(cpy|set|move|cmp)|str(len|cmp|ncmp|chr)|malloc|calloc|realloc|free$|mmap|munmap|futex|epoll_|clock_gettime|gettimeofday|sched_yield|nanosleep|read$|write$|sendto$|recvfrom$|vfprintf|lseek$|syscall$|\[unknown\])/;
export const KERNEL = "Kernel";
export const STANDARD = "Standard Library";
export const RUNTIME_GROUP = "Runtime";
export const NATIVE_GROUP = "Native";
export const APPLICATION = "Application";

/**
 * The group a frame is shown under, read from its name; application is what
 * no rule claims. Kernel is decided by stack position in groupsOf.
 */
export function groupOf(name: string): string {
  if (RUNTIME.test(name)) return RUNTIME_GROUP;
  if (NATIVE.test(name)) return NATIVE_GROUP;
  if (/^(System\.|Interop\/|java\.|javax\.|jdk\.|sun\.|runtime\.|internal\/|net\.|net\/|Module\.|Socket\.)/.test(name)) return STANDARD;
  const library = libraryOf(name);
  if (library === "native") return APPLICATION;
  if (!library.includes("/") && !library.includes(".") && /^[a-z]+$/.test(library)) return STANDARD === library ? STANDARD : /^(fmt|os|io|sync|time|bufio|bytes|strings|strconv|sort|syscall|reflect|context|encoding|compress|crypto|math|regexp)$/.test(library) ? STANDARD : library;
  return library;
}

/** Each box's group; everything from a kernel entry down is Kernel. */
export function groupsOf(data: FlameData): string[] {
  const parents = parentsOf(data.nodes);
  const groups: string[] = [];
  data.nodes.forEach((node, i) => {
    const name = data.names[node.name] ?? "";
    const parent = parents[i];
    groups[i] = node.level === 0 ? "" : (parent >= 0 && groups[parent] === KERNEL) || KERNEL_ENTRY.test(name) ? KERNEL : groupOf(name);
  });
  return groups;
}

/**
 * Drops frames of hidden groups that lead to no visible frame; their time stays
 * on the frame that called them, so a runtime frame above application code stays.
 */
export function hideGroups(data: FlameData, hidden: ReadonlySet<string>): FlameData {
  if (!hidden.size) return data;
  const parents = parentsOf(data.nodes);
  const groups = groupsOf(data);
  const drop = data.nodes.map((node, i) => node.level > 0 && hidden.has(groups[i]));
  // Nodes come level by level, so children are seen before parents going back.
  for (let i = data.nodes.length - 1; i >= 0; i--) if (!drop[i] && parents[i] >= 0) drop[parents[i]] = false;
  const self = data.nodes.map((node) => node.self);
  for (let i = data.nodes.length - 1; i >= 0; i--) if (drop[i] && parents[i] >= 0) self[parents[i]] += self[i];
  return { ...data, nodes: data.nodes.flatMap((node, i) => (drop[i] ? [] : [{ ...node, self: self[i] }])) };
}

/**
 * Datadog's collapsed frames: a run of frames of one group becomes one box,
 * unless that group is expanded. Application frames never collapse.
 */
export function collapseGroups(data: FlameData, expanded: ReadonlySet<string> | "all"): FlameData {
  if (expanded === "all") return data;
  const parents = parentsOf(data.nodes);
  const groups = groupsOf(data);
  const names = [...data.names];
  const ids = new Map(names.map((name, i) => [name, i]));
  const shown: Array<FlameBox | null> = [];
  const into = new Array<number>(data.nodes.length).fill(-1);
  data.nodes.forEach((node, i) => {
    const parent = parents[i];
    const owner = parent >= 0 ? into[parent] : -1;
    const group = groups[i];
    if (owner >= 0 && group && group !== APPLICATION && !expanded.has(group) && shown[owner]?.group === group) {
      const box = shown[owner]!;
      box.self += node.self;
      box.frames = (box.frames ?? 1) + 1;
      into[i] = owner;
      return;
    }
    into[i] = shown.length;
    shown.push({ ...node, level: owner >= 0 ? shown[owner]!.level + 1 : node.level, group: group || undefined, frames: 1 });
  });
  const nodes = (shown as FlameBox[]).map((box) => {
    if ((box.frames ?? 1) < 2 || !box.group) return box;
    if (!ids.has(box.group)) { ids.set(box.group, names.length); names.push(box.group); }
    return { ...box, name: ids.get(box.group)! };
  });
  nodes.sort((a, b) => a.level - b.level || a.start - b.start);
  return { ...data, names, nodes };
}

/** The library or package a function belongs to, read from its name. */
export function libraryOf(name: string): string {
  if (name.includes("::")) return name.split("::")[0];
  const slash = name.lastIndexOf("/");
  if (slash > 0 && /\.(py|js|ts|rb|php)\b/.test(name)) return name.slice(0, name.indexOf("/", 1) > 0 ? name.indexOf("/", 1) : slash);
  if (slash > 0) {
    // Go: net/http.(*conn).serve, github.com/a/b.Run
    const tail = name.slice(slash + 1);
    return name.slice(0, slash + 1) + tail.split(".")[0];
  }
  if (name.startsWith("V8::")) return "v8";
  if (name.includes(".")) {
    const parts = name.split(".");
    // .NET and Java name a namespace first; Go's own runtime has one part.
    return /^[A-Z]/.test(parts[0]) && parts.length > 2 ? parts.slice(0, 2).join(".") : parts[0];
  }
  return "native";
}

/** Self and total per function; a recursive function counts its outermost call. */
export function functionShares(data: FlameData): FunctionShare[] {
  const parents = parentsOf(data.nodes);
  const rows = new Map<string, FunctionShare>();
  data.nodes.forEach((node, i) => {
    const name = data.names[node.name];
    if (node.level === 0 || !name) return;
    const row = rows.get(name) ?? { name, self: 0, total: 0, library: libraryOf(name) };
    row.self += node.self;
    let nested = false;
    for (let p = parents[i]; p >= 0 && !nested; p = parents[p]) nested = data.names[data.nodes[p].name] === name;
    if (!nested) row.total += node.total;
    rows.set(name, row);
  });
  return [...rows.values()].sort((a, b) => b.self - a.self || b.total - a.total);
}

export function libraryShares(functions: FunctionShare[]): LibraryShare[] {
  const rows = new Map<string, LibraryShare>();
  for (const fn of functions) {
    const row = rows.get(fn.library) ?? { name: fn.library, self: 0, functions: 0 };
    row.self += fn.self;
    row.functions += 1;
    rows.set(fn.library, row);
  }
  return [...rows.values()].filter((row) => row.self > 0).sort((a, b) => b.self - a.self);
}

interface Trie { name: string; total: number; self: number; children: Map<string, Trie> }

function flatten(root: Trie): FlameData {
  const names: string[] = [];
  const ids = new Map<string, number>();
  const nodes: ObsFlameNode[] = [];
  let level: Array<{ trie: Trie; start: number }> = [{ trie: root, start: 0 }];
  for (let depth = 0; level.length; depth++) {
    const next: typeof level = [];
    for (const { trie, start } of level) {
      if (!ids.has(trie.name)) { ids.set(trie.name, names.length); names.push(trie.name); }
      nodes.push({ level: depth, start, total: trie.total, self: trie.self, name: ids.get(trie.name)! });
      let x = start;
      for (const child of [...trie.children.values()].sort((a, b) => b.total - a.total)) { next.push({ trie: child, start: x }); x += child.total; }
    }
    level = next;
  }
  return { names, nodes, total: root.total };
}

const trie = (name: string): Trie => ({ name, total: 0, self: 0, children: new Map() });
const childOf = (parent: Trie, name: string): Trie => {
  const found = parent.children.get(name);
  if (found) return found;
  const made = trie(name);
  parent.children.set(name, made);
  return made;
};

/** One function with all its callers merged and all its callees merged. */
export function sandwich(data: FlameData, fn: string): { callers: FlameData; callees: FlameData } | null {
  const parents = parentsOf(data.nodes);
  const children = data.nodes.map(() => [] as number[]);
  parents.forEach((p, i) => { if (p >= 0) children[p].push(i); });
  const nameAt = (i: number) => data.names[data.nodes[i].name] ?? "?";
  const callers = trie(fn);
  const callees = trie(fn);
  const addBelow = (into: Trie, i: number) => {
    into.total += data.nodes[i].total;
    into.self += data.nodes[i].self;
    for (const c of children[i]) addBelow(childOf(into, nameAt(c)), c);
  };
  let seen = false;
  data.nodes.forEach((node, i) => {
    if (nameAt(i) !== fn || node.level === 0) return;
    let nested = false;
    for (let p = parents[i]; p >= 0 && !nested; p = parents[p]) nested = nameAt(p) === fn;
    if (nested) return;
    seen = true;
    addBelow(callees, i);
    callers.total += node.total;
    let at = callers;
    // Stops at the first level below the root, which is only "total".
    for (let p = parents[i]; p >= 0 && data.nodes[p].level > 0; p = parents[p]) {
      at = childOf(at, nameAt(p));
      at.total += node.total;
    }
  });
  return seen ? { callers: flatten(callers), callees: flatten(callees) } : null;
}

// --- Call graph ---

export interface CallNode { name: string; self: number; total: number }
export interface CallEdge { from: string; to: string; value: number; indirect: boolean }

/** A function's own name and where it lives, for a box too small for both. */
export function splitFunctionName(name: string): { short: string; home: string } {
  const slash = name.lastIndexOf("/");
  const tail = slash >= 0 ? name.slice(slash + 1) : name;
  const path = slash >= 0 ? name.slice(0, slash) : "";
  const paren = tail.indexOf("(");
  const head = paren >= 0 ? tail.slice(0, paren) : tail;
  const dots = head.split(".").filter(Boolean);
  if (dots.length > 2 && paren < 0) return { short: dots.slice(-2).join("."), home: [path, ...dots.slice(0, -2)].filter(Boolean).join("/") };
  return { short: tail, home: path };
}

/**
 * Functions as nodes and calls as edges. Most frames are noise, so like pprof
 * and Datadog it starts from what weighs something: under 0.5% of the profile
 * no node, under 0.1% no edge, and "other" (frames the store merged) is no
 * function. An indirect edge skips hidden frames and is dropped when the callee
 * has a direct caller. With focus, only that function's callers and callees stay.
 */
export function callGraph(data: FlameData, limit: number, focus?: string | null): { nodes: CallNode[]; edges: CallEdge[]; hidden: number } {
  const parents = parentsOf(data.nodes);
  const worth = functionShares(data).filter((f) => f.name !== "other" && f.total >= data.total * 0.005).sort((a, b) => b.total - a.total);
  const wide = focus ? 400 : limit;
  const shares = worth.slice(0, wide);
  const kept = new Set(shares.map((f) => f.name));
  const edges = new Map<string, CallEdge>();
  const above = data.nodes.map(() => -1);
  data.nodes.forEach((node, i) => {
    const parent = parents[i];
    const name = data.names[node.name];
    if (parent >= 0) above[i] = data.nodes[parent].level > 0 && kept.has(data.names[data.nodes[parent].name]) ? parent : above[parent];
    if (node.level === 0 || !kept.has(name) || above[i] < 0) return;
    const from = data.names[data.nodes[above[i]].name];
    if (from === name) return;
    const key = `${from}\0${name}`;
    const edge = edges.get(key) ?? { from, to: name, value: 0, indirect: above[i] !== parent };
    edge.value += node.total;
    if (above[i] === parent) edge.indirect = false;
    edges.set(key, edge);
  });
  const hasDirect = new Set([...edges.values()].filter((e) => !e.indirect).map((e) => e.to));
  let list = [...edges.values()].filter((e) => e.value >= data.total * 0.001 && !(e.indirect && hasDirect.has(e.to)));
  let nodes = shares;
  if (focus && kept.has(focus)) {
    const walk = (next: (e: CallEdge) => [string, string]) => {
      const seen = new Set([focus]);
      for (const queue = [focus]; queue.length;) {
        const at = queue.pop()!;
        for (const e of list) { const [a, b] = next(e); if (a === at && !seen.has(b)) { seen.add(b); queue.push(b); } }
      }
      return seen;
    };
    const down = walk((e) => [e.from, e.to]), up = walk((e) => [e.to, e.from]);
    const near = new Set([...down, ...up]);
    nodes = shares.filter((f) => near.has(f.name)).slice(0, limit);
    const inView = new Set(nodes.map((f) => f.name));
    list = list.filter((e) => inView.has(e.from) && inView.has(e.to) && ((down.has(e.from) && down.has(e.to)) || (up.has(e.from) && up.has(e.to))));
  }
  return { nodes: nodes.map((f) => ({ name: f.name, self: f.self, total: f.total })), edges: list, hidden: Math.max(0, worth.length - nodes.length) };
}

// --- Colour ---

/** The token a group's frames are drawn in; application code is the one strong hue family. */
export function groupColor(group: string): string {
  if (group === KERNEL) return "--orange-200";
  if (group === RUNTIME_GROUP) return "--purple-200";
  if (group === NATIVE_GROUP) return "--amber-200";
  if (group === STANDARD) return "--neutral-200";
  if (group === APPLICATION) return "--blue-200";
  const hues = ["--blue-200", "--cyan-200", "--green-200"];
  let hash = 0;
  for (const c of group) hash = (hash * 31 + c.charCodeAt(0)) | 0;
  return hues[Math.abs(hash) % hues.length];
}

/** Which group each function name belongs to; a collapsed box is named after its group. */
export function groupByName(data: FlameData): Map<string, string> {
  const groups = groupsOf(data);
  const out = new Map<string, string>();
  data.nodes.forEach((node, i) => { if (groups[i] && !out.has(data.names[node.name])) out.set(data.names[node.name], groups[i]); });
  return out;
}

// --- Comparison ---

export interface CompareRow { name: string; a: number; b: number; change: number }

/** Each function's self time per minute in A and B, biggest change first. */
export function compareProfiles(a: FlameData, aSeconds: number, b: FlameData, bSeconds: number): CompareRow[] {
  const rows = new Map<string, CompareRow>();
  const add = (data: FlameData, seconds: number, side: "a" | "b") => {
    for (const fn of functionShares(data)) {
      if (!fn.self) continue;
      const row = rows.get(fn.name) ?? { name: fn.name, a: 0, b: 0, change: 0 };
      row[side] = (fn.self / seconds) * 60;
      rows.set(fn.name, row);
    }
  };
  add(a, aSeconds || 1, "a");
  add(b, bSeconds || 1, "b");
  const out = [...rows.values()];
  for (const row of out) row.change = row.b - row.a;
  return out.sort((x, y) => Math.abs(y.change) - Math.abs(x.change));
}

/** The function behind most of the difference: the largest change in the direction the whole profile went, and its share of everything that went that way. Null when A and B hardly differ. */
export function mainChange(rows: ReadonlyArray<CompareRow>): { name: string; change: number; share: number } | null {
  const net = rows.reduce((sum, row) => sum + row.change, 0), before = rows.reduce((sum, row) => sum + row.a, 0);
  if (!before || Math.abs(net) < before * 0.05) return null;
  const same = rows.filter((row) => Math.sign(row.change) === Math.sign(net));
  const top = same.reduce((best, row) => (Math.abs(row.change) > Math.abs(best.change) ? row : best));
  return { name: top.name, change: top.change, share: top.change / same.reduce((sum, row) => sum + row.change, 0) };
}

// --- Insights ---

export interface ProfileInsight { key: string; title: string; severity: "high" | "medium" | "info"; category: string; detail: string; share?: number }

const shareOf = (functions: FunctionShare[], total: number, pattern: RegExp) => (total ? (100 * functions.filter((f) => pattern.test(f.name)).reduce((sum, f) => sum + f.self, 0)) / total : 0);

/** What a CPU profile points at, by fixed rules over its numbers. */
export function profileInsights(data: FlameData, throttlePct: number | null | undefined, previousTotal?: number, previousSeconds?: number, seconds?: number): ProfileInsight[] {
  const functions = functionShares(data);
  const out: ProfileInsight[] = [];
  const rule = (key: string, title: string, severity: ProfileInsight["severity"], category: string, share: number, detail: string) => out.push({ key, title, severity, category, share, detail });
  if (throttlePct !== null && throttlePct !== undefined && throttlePct >= 10) rule("starvation", "CPU starvation", throttlePct >= 25 ? "high" : "medium", "Latency", throttlePct, `The service's pods hit their CPU limit in ${throttlePct.toFixed(0)}% of CPU periods. While throttled, nothing runs, so requests wait. Raise the limit or reduce the work.`);
  const gc = shareOf(functions, data.total, /(Scavenge|MarkCompact|ConcurrentMarking|MarkingVisitor|gcBgMarkWorker|gcDrain|runtime\.mallocgc|GCHeap|gc_heap|SVR::|WKS::|G1|ParallelGC)/);
  if (gc >= 10) rule("gc", "High garbage collection", gc >= 25 ? "high" : "medium", "Memory", gc, `Garbage collection takes ${gc.toFixed(0)}% of self CPU. Look for code that allocates a lot per request.`);
  const compile = shareOf(functions, data.total, /(v8::internal::(compiler|Parser|PreParser|Scanner|Compiler)|OptimizingCompile|ScriptCompiler|Tier0|JIT_|Jit|C1Compile|C2Compile)/);
  if (compile >= 10) rule("compile", "High compile time", compile >= 25 ? "high" : "medium", "CPU", compile, `Compiling code takes ${compile.toFixed(0)}% of self CPU. This is normal right after a start; if it stays, the process may be restarting or generating code repeatedly.`);
  const lock = shareOf(functions, data.total, /(_raw_spin|futex|sched_yield|pthread_mutex|Monitor\.|LowLevelLifoSemaphore|SpinWait)/);
  if (lock >= 15) rule("locks", "Threads spinning or contending", lock >= 30 ? "high" : "medium", "Concurrency", lock, `Locks, spinning and thread hand-offs take ${lock.toFixed(0)}% of self CPU. Idle thread pools can also look like this.`);
  const groups = groupsOf(data);
  const kernel = data.total ? (100 * data.nodes.reduce((sum, node, i) => sum + (groups[i] === KERNEL ? node.self : 0), 0)) / data.total : 0;
  if (kernel >= 40) rule("kernel", "Most time is in the kernel", "medium", "CPU", kernel, `${kernel.toFixed(0)}% of self CPU runs in the kernel: system calls, network or file I/O rather than application code.`);
  const unknown = shareOf(functions, data.total, /^\[unknown\]$/);
  if (unknown >= 25) rule("symbols", "Functions cannot be named", "info", "Profiler", unknown, `${unknown.toFixed(0)}% of samples have no function name, usually because the program's binary has no symbols.`);
  if (previousTotal && previousSeconds && seconds) {
    const change = ((data.total / seconds) / (previousTotal / previousSeconds) - 1) * 100;
    if (change >= 50) rule("regression", "More CPU than the period before", change >= 100 ? "high" : "medium", "CPU", change, `CPU per minute rose ${change.toFixed(0)}% against the previous period. Compare the two to see which functions grew.`);
  }
  const order = { high: 0, medium: 1, info: 2 };
  return out.sort((a, b) => order[a.severity] - order[b.severity] || (b.share ?? 0) - (a.share ?? 0));
}
