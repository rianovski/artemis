import assert from "node:assert/strict";
import { explainIssue } from "./observabilityHealth.ts";
import { checkCauses, foldTimeline, issueStory, shortImage, shortPod, splitSignals } from "./observabilityIssueStory.ts";

const POD = "orders-api-6594f67c7d-wtnqg";
const now = Date.parse("2026-11-30T13:40:00Z");
const crashLoop = {
  id: "w", severity: "critical", entity: { kind: "workload", namespace: "prod", name: "orders-api" }, title: "No replica available",
  since: "2026-11-09T10:00:00Z", sources: ["workload", "container", "security"],
  signals: [
    { source: "workload", severity: "critical", title: "No replica available", detail: "0 of 1 replicas are available", reason: "replicas", view: "kubernetes" },
    { source: "container", severity: "critical", title: "CrashLoopBackOff", detail: `container ordersapi of pod ${POD} is waiting`, reason: "waiting:CrashLoopBackOff", view: "kubernetes", ref: POD },
    { source: "container", severity: "warning", title: "Error", detail: `container ordersapi of pod ${POD} was terminated with exit code 1`, reason: "terminated:Error", value: 1, view: "kubernetes", ref: POD },
    { source: "security", severity: "warning", title: "Program run from a temporary directory", detail: "TD-003 · 5450 detections", view: "siem" },
  ],
  changes: [
    { time: "2026-11-30T13:36:00Z", kind: "k8s", title: `Pod ${POD} BackOff`, detail: `Back-off restarting failed container ordersapi in pod ${POD}_prod(a126cb97-017e-4c8e-ae0f-4d3761e8bc46) (1671581×)` },
    { time: "2026-11-30T13:36:00Z", kind: "terminated", title: `${POD} Error`, detail: "container ordersapi · prod" },
    { time: "2026-11-30T13:36:00Z", kind: "restart", title: `${POD} restart 1×`, detail: "container ordersapi · prod" },
    { time: "2026-11-30T13:35:00Z", kind: "k8s", title: `Pod ${POD} Pulling`, detail: 'Pulling image "harbor.example/demo/lms-api:432513" (71235×)' },
    { time: "2026-11-30T13:29:00Z", kind: "k8s", title: `Pod ${POD} Pulled`, detail: 'Successfully pulled image "harbor.example/demo/lms-api:432513" in 227ms. Image size: 139943635 bytes. (67068×)' },
  ],
};

{ // names what is broken and the figures behind it
  const s = issueStory(crashLoop);
  assert.equal(s.headline, "Container ordersapi crashes at start-up (exit code 1)");
  assert.deepEqual(s.facts, [{ label: "Ready", value: "0 / 1", tone: "bad" }, { label: "Exit code", value: "1", tone: "bad" }, { label: "Back-offs", value: "1,671,581" }, { label: "Image", value: "lms-api:432513" }]);
  assert.equal(s.pod, POD);
  assert.equal(s.container, "ordersapi");
}

{ // other container failures get their own sentence; no container signal, no headline
  const pull = { ...crashLoop, changes: [], signals: [{ ...crashLoop.signals[1], title: "ImagePullBackOff", reason: "waiting:ImagePullBackOff" }] };
  assert.equal(issueStory(pull).headline, "Container ordersapi cannot start: its image cannot be pulled");
  const oom = { ...crashLoop, changes: [], signals: [{ ...crashLoop.signals[2], reason: "terminated:OOMKilled", value: 137 }] };
  assert.equal(issueStory(oom).headline, "Container ordersapi runs out of memory and is killed");
  assert.equal(issueStory({ ...crashLoop, changes: [], signals: [crashLoop.signals[0]] }).headline, null);
}

{ // a security signal on the same workload is set apart, unless it is all there is
  const { direct, background } = splitSignals(crashLoop.signals);
  assert.deepEqual(direct.map((s) => s.source), ["workload", "container", "container"]);
  assert.deepEqual(background.map((s) => s.source), ["security"]);
  assert.deepEqual(splitSignals([crashLoop.signals[3]]).direct.length, 1);
}

{ // holds the replica causes against the signals: crash confirmed, Pending and rollout ruled out
  const x = explainIssue(crashLoop)!;
  const causes = checkCauses(x, crashLoop, now);
  assert.equal(causes[0].verdict, "match");
  assert.match(causes[0].text, /crash at start-up/);
  assert.equal(causes[0].why, "CrashLoopBackOff and exit code 1");
  assert.deepEqual(causes.filter((c) => c.verdict === "ruled_out").map((c) => c.why), ["the pod was placed on a node: its container ran", "it has lasted too long for a rollout"]);
  assert.equal(causes.at(-1)?.verdict, "ruled_out");
  // a fresh issue with no signals to go on leaves the rollout open
  const fresh = { ...crashLoop, since: new Date(now - 5 * 60_000).toISOString(), signals: [crashLoop.signals[0]] };
  assert.ok(checkCauses(x, fresh, now).every((c) => c.verdict === "open"));
  // an explanation without checks keeps its causes, open and in order
  const other = { ...x, title: "Something else" };
  assert.deepEqual(checkCauses(other, crashLoop, now).map((c) => c.text), x.causes);
}

{ // folds the crash loop and image pulls into one row each, newest first, start last
  const rows = foldTimeline(crashLoop.changes, crashLoop.since);
  assert.deepEqual(rows.map((r) => r.label), ["Crash loop", "Image", "Started"]);
  assert.equal(rows[0].count, 1671581);
  assert.equal(rows[0].detail, "pod …wtnqg");
  assert.equal(rows[1].title, "Pulls lms-api:432513");
  assert.equal(rows[1].detail, "140 MB");
  assert.equal(rows[1].count, 71235);
  assert.ok(rows[2].first);
  // a release stays its own row
  const release = foldTimeline([{ time: "2026-11-30T12:00:00Z", kind: "deploy", title: "lms-api 432513", detail: "" }]);
  assert.deepEqual(release.map((r) => [r.label, r.title]), [["deploy", "lms-api 432513"]]);
}

{ // short names
  assert.equal(shortPod(POD), "…wtnqg");
  assert.equal(shortPod("api"), "api");
  assert.equal(shortImage("harbor.example/demo/lms-api:432513"), "lms-api:432513");
}
