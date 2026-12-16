import assert from "node:assert/strict";
import { compensatingControls, cweName, decodeCvss, roundUp, urgencyOf } from "./observabilityCvss.ts";

// Scores from the FIRST CVSS 3.1 calculator for these vectors.
const cases: Array<[string, number, string]> = [
  ["CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H", 9.8, "Critical"],
  ["CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:H/A:H", 10, "Critical"], // Log4Shell
  ["CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H", 7.5, "High"], // HTTP/2 rapid reset
  ["CVSS:3.1/AV:N/AC:L/PR:N/UI:R/S:C/C:L/I:L/A:N", 6.1, "Medium"], // reflected XSS
  ["CVSS:3.1/AV:L/AC:L/PR:L/UI:N/S:U/C:H/I:H/A:H", 7.8, "High"],
  ["CVSS:3.0/AV:N/AC:H/PR:N/UI:N/S:U/C:H/I:N/A:N", 5.9, "Medium"],
  ["CVSS:3.1/AV:L/AC:H/PR:H/UI:R/S:U/C:L/I:N/A:N", 1.8, "Low"],
  ["CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:N", 0, "None"],
];
for (const [vector, score, severity] of cases) {
  const d = decodeCvss(vector);
  assert.ok(d, vector);
  assert.equal(d.score, score, `${vector} scores ${score}`);
  assert.equal(d.severity, severity, `${vector} is ${severity}`);
}
assert.equal(roundUp(4.02), 4.1, "Roundup goes up");
assert.equal(roundUp(4.0), 4.0, "and leaves a whole tenth alone");

const v4 = decodeCvss("CVSS:4.0/AV:N/AC:L/AT:N/PR:N/UI:N/VC:H/VI:H/VA:H/SC:N/SI:N/SA:N");
assert.ok(v4 && v4.score === null, "4.0 is decoded but not scored");
assert.equal(v4?.metrics.find((m) => m.key === "VC")?.name, "Confidentiality (this system)");
assert.equal(decodeCvss("not a vector"), null);
assert.equal(decodeCvss("CVSS:3.1/XX:Y")?.metrics ?? null, null);

const log4shell = decodeCvss(cases[1][0])!;
assert.equal(urgencyOf({ kev: true, epss: 0.94, score: log4shell.score, vector: log4shell.values }).level, "now", "known exploited is fix now");
assert.equal(urgencyOf({ score: 9.8, vector: decodeCvss(cases[0][0])!.values, epss: 0.001 }).level, "now", "remote, unauthenticated and critical is fix now");
assert.equal(urgencyOf({ score: 7.8, vector: decodeCvss(cases[4][0])!.values, epss: 0.0004 }).level, "soon", "local high is this sprint");
const low = urgencyOf({ score: 1.8, vector: decodeCvss(cases[6][0])!.values, epss: 0.0002 });
assert.equal(low.level, "plan");
assert.ok(low.why.some((w) => w.includes("local")), "and says why");
assert.equal(urgencyOf({ severity: "High" }).level, "soon", "a severity alone is enough to rank");

const remote = compensatingControls(decodeCvss(cases[2][0])!.values);
assert.ok(remote.some((c) => c.includes("NetworkPolicy")), "network reach suggests a NetworkPolicy");
assert.ok(remote.some((c) => c.includes("denial of service")), "availability-only suggests limits and replicas");
assert.ok(compensatingControls(log4shell.values).some((c) => c.includes("capabilities")), "a scope change suggests dropping capabilities");
assert.ok(compensatingControls(decodeCvss(cases[4][0])!.values).some((c) => c.includes("exec")), "local reach suggests closing exec");
assert.equal(cweName("cwe-79"), "Cross-site scripting");
console.log("Observability CVSS test: PASS");
