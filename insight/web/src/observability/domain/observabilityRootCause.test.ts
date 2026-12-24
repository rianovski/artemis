import assert from "node:assert/strict";
import { bucketStep, correlate, onset, rootCauseGraph, rootCauseVerdict, spreadChain, storyOf, type IssueLike, type MapEdgeLike, type MapNodeLike } from "./observabilityRootCause.ts";

const T0 = Date.parse("2026-12-16T10:00:00Z") / 1000;
const iso = (min: number) => new Date((T0 + min * 60) * 1000).toISOString();
const issue = (name: string, severity: IssueLike["severity"], sinceMin: number, extra: Partial<IssueLike> = {}): IssueLike =>
  ({ id: name, severity, title: `${name} is failing`, since: iso(sinceMin), entity: { kind: "service", name }, signals: [], changes: [], ...extra });

// bucketStep / onset
assert.equal(bucketStep(T0, T0 + 3600), 60, "an hour in one-minute buckets");
assert.equal(bucketStep(T0, T0 + 86400), 1800, "a day in half hours");
assert.equal(onset([1, 0, 1, 2, 9, 12]), 4, "the climb, not the noise before it");
assert.equal(onset([0, 0, 0]), null, "no errors, no onset");
assert.equal(onset([1, 2, 2]), null, "below three is noise");

// correlate: a release, then errors, then the alert
{
  const errors = [{ service: "api", message: "x", http_status: "500", count: 60, points: [
    { t: T0 + 5 * 60, v: 1 }, { t: T0 + 20 * 60, v: 1 }, { t: T0 + 32 * 60, v: 20 }, { t: T0 + 33 * 60, v: 40 } ] },
  { service: "web", message: "y", http_status: "502", count: 3, points: [{ t: T0 + 33 * 60, v: 3 }] }];
  const logVolume = [{ name: "info", points: [{ t: T0 + 33 * 60, v: 500 }] }, { name: "error", points: [{ t: T0 + 33 * 60, v: 7 }] }];
  const c = correlate({
    from: T0, to: T0 + 3600,
    releases: [{ time: iso(10), kind: "deploy", title: "api 1.4" }, { time: iso(30), kind: "deploy", title: "api 1.5" }, { time: iso(-300), kind: "deploy", title: "too old" }],
    issues: [issue("api", "critical", 34), issue("web", "warning", 35, { changes: [{ time: iso(30), kind: "deploy", title: "api 1.5" }] })],
    errors, logVolume,
  });
  assert.equal(c.buckets.length, 60);
  assert.equal(c.buckets[33].errors, 43, "every service's errors in the bucket");
  assert.equal(c.buckets[33].logs, 7, "only the error level when split by level");
  assert.equal(c.logsLabel, "error log lines");
  assert.deepEqual(c.deploys.map((d) => d.title), ["api 1.4", "api 1.5"], "in range and deduplicated");
  assert.equal(c.firstAlert?.who, "api");
  assert.equal(c.errorOnset, T0 + 32 * 60, "errors climbed before the alert fired");
  assert.equal(c.suspect?.deploy.title, "api 1.5", "the last release before the trouble");
  assert.equal(c.suspect?.lead, 120, "two minutes before the climb");

  const web = correlate({ from: T0, to: T0 + 3600, releases: [], issues: [issue("api", "critical", 34), issue("web", "warning", 35)], errors, logVolume, focus: { name: "web" } });
  assert.equal(web.buckets[33].errors, 3, "a focused node shows only its own errors");
  assert.deepEqual(web.alerts.map((a) => a.who), ["web"]);
}

// correlate: no release near the trouble
{
  const c = correlate({ from: T0, to: T0 + 3600, releases: [{ time: iso(-200), kind: "deploy", title: "old" }], issues: [issue("api", "critical", 50)], logVolume: [{ name: "total", points: [{ t: T0 + 60, v: 9 }] }] });
  assert.equal(c.suspect, null);
  assert.equal(c.logsLabel, "log lines", "no level split: every line");
  assert.equal(c.buckets[1].logs, 9);
}

// rootCauseGraph: web → api → db, api failing on a timeout against db
const node = (id: string, health: MapNodeLike["health"], extra: Partial<MapNodeLike> = {}): MapNodeLike => ({ id, name: id, kind: "service", health, rps: 10, error_pct: 0, p95_ms: 50, ...extra });
const edge = (source: string, target: string, error_pct = 0): MapEdgeLike => ({ source, target, rps: 5, error_pct });
{
  const map = { nodes: [node("web", "warn"), node("api", "critical"), node("db", "unknown", { kind: "database" }), node("cache", "ok", { kind: "cache" }), node("idle", "ok")],
    edges: [edge("web", "api", 8), edge("api", "db", 40), edge("api", "cache")] };
  const errors = [{ service: "api", message: "pq: context deadline exceeded", http_status: "500", count: 90, points: [] }];
  const g = rootCauseGraph(map, [issue("api", "critical", 30)], errors)!;
  assert.equal(g.root?.id, "db", "a dependency-side error hands the blame to the callee that fails");
  assert.deepEqual(g.nodes.filter((n) => n.role === "symptom").map((n) => n.id).sort(), ["api", "web"]);
  assert.ok(g.nodes.some((n) => n.id === "cache" && n.role === "neighbor"), "a healthy neighbour stays for context");
  assert.ok(!g.nodes.some((n) => n.id === "idle"), "unconnected healthy services are left out");
  assert.ok(g.edges.find((e) => e.source === "api" && e.target === "db")?.failing);
  assert.match(g.reason, /40% of calls to db fail/);
  assert.equal(g.root?.blamedBy?.name, "api");
  assert.equal(g.root?.blamedBy?.diagnosis?.title, "Timeout");
  assert.match(rootCauseVerdict(g, null), /^Most likely starts at db\./);

  const own = rootCauseGraph(map, [issue("api", "critical", 30)], [{ service: "api", message: "NullPointerException at Foo", http_status: "500", count: 5, points: [] }])!;
  assert.equal(own.root?.id, "api", "a bug in the service keeps the blame there");
  assert.match(rootCauseVerdict(own, null), /null or missing value/);
}

// rootCauseGraph: nothing failing, and a failing cycle
assert.equal(rootCauseGraph({ nodes: [node("a", "ok")], edges: [] }, []), null);
assert.equal(rootCauseGraph(null, []), null);
{
  const g = rootCauseGraph({ nodes: [node("a", "warn"), node("b", "critical")], edges: [edge("a", "b"), edge("b", "a")] }, [])!;
  assert.equal(g.root?.id, "b", "in a cycle the critical one stands in");
}

// verdict with a suspect release
{
  const c = correlate({ from: T0, to: T0 + 3600, releases: [{ time: iso(20), kind: "deploy", title: "api 1.5" }], issues: [issue("api", "critical", 26)] });
  assert.match(rootCauseVerdict(null, c, issue("api", "critical", 26)), /Worst right now: api.*6 min after release “api 1\.5”/);
  const quiet = correlate({ from: T0, to: T0 + 3600, releases: [], issues: [issue("api", "critical", 26)] });
  assert.match(rootCauseVerdict(null, quiet), /No release in this window/);
}

// spreadChain: release → root → symptoms → alert
{
  const map = { nodes: [node("web", "warn"), node("api", "critical"), node("db", "unknown", { kind: "database" })], edges: [edge("web", "api", 8), edge("api", "db", 40)] };
  const issues = [issue("api", "critical", 34), issue("web", "warning", 36)];
  const g = rootCauseGraph(map, issues, [{ service: "api", message: "context deadline exceeded", http_status: "500", count: 9, points: [] }]);
  const c = correlate({ from: T0, to: T0 + 3600, releases: [{ time: iso(30), kind: "deploy", title: "api 1.5" }], issues, errors: [{ service: "api", message: "x", http_status: "500", count: 9, points: [{ t: T0 + 32 * 60, v: 30 }] }] });
  const steps = spreadChain(g, c);
  assert.deepEqual(steps.map((s) => s.kind), ["release", "root", "symptom", "alert"]);
  assert.equal(steps[1].title, "db");
  assert.equal(steps[1].detail, "Timeout", "a blamed dependency carries its caller's diagnosis");
  assert.equal(steps[1].t, T0 + 32 * 60, "the root starts at the error climb");
  assert.deepEqual(steps[2].names, ["api", "web"], "earliest symptom first");
  assert.equal(steps[3].t, T0 + 34 * 60);
  assert.deepEqual(spreadChain(null, null), []);
}

// correlate: trouble elsewhere, or older than the window, does not start the story
{
  const map = { nodes: [node("web", "warn"), node("api", "critical"), node("jobs", "warn")], edges: [edge("web", "api", 8)] };
  const issues = [
    issue("jobs-6c8d97b5f4-x2kfp", "warning", -300, { entity: { kind: "pod", name: "jobs-6c8d97b5f4-x2kfp" } }), issue("mailer", "critical", 5),
    issue("api-7d9c5b8f6d-abcde", "warning", -2000, { entity: { kind: "pod", name: "api-7d9c5b8f6d-abcde" } }), issue("api", "critical", 34),
  ];
  const errors = [{ service: "api", message: "x", http_status: "500", count: 60, points: [{ t: T0 + 2 * 60, v: 1 }, { t: T0 + 32 * 60, v: 30 }] }];
  const releases = [{ time: iso(28), kind: "deploy", title: "api v2" }, { time: iso(31), kind: "deploy", title: "mailer v9" }];
  const story = storyOf(rootCauseGraph(map, issues));
  assert.deepEqual([...story].sort(), ["api", "web"]);
  const input = { from: T0, to: T0 + 3600, releases, issues, errors };
  const c = correlate({ ...input, story });
  assert.equal(c.firstAlert?.t, T0 + 34 * 60, "not the pod that has restarted since yesterday, nor the mailer");
  assert.equal(c.began, T0 + 32 * 60);
  assert.equal(c.suspect?.deploy.title, "api v2", "the story's own release, though another shipped later");
  assert.equal(correlate(input).firstAlert?.who, "mailer", "without a story, the first alert of the window");
  assert.equal(correlate({ ...input, story, releases: releases.slice(1) }).suspect?.deploy.title, "mailer v9", "another service's release when the story has none");

  // Nothing began in the window: it says so instead of naming the window's start.
  const old = correlate({ ...input, story, issues: issues.slice(2, 3), errors: [] });
  assert.deepEqual([old.before, old.began, old.suspect], [true, T0, null]);
  assert.equal(c.before, false);
}

// rootCauseGraph: a dependency that is judged failing itself still shows what its caller logs about it
{
  const map = { nodes: [node("api", "critical"), node("pay.example.com", "warn", { kind: "external" })], edges: [edge("api", "pay.example.com", 6)] };
  const g = rootCauseGraph(map, [issue("api", "critical", 34)], [{ service: "api", message: "context deadline exceeded", http_status: "504", count: 9, points: [] }]);
  assert.equal(g?.root?.name, "pay.example.com");
  assert.equal(g?.root?.blamedBy?.name, "api");
  assert.equal(g?.root?.blamedBy?.diagnosis?.title, "Timeout");
}
