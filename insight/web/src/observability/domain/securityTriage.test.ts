import assert from "node:assert/strict";
import type { ObsCatalogService, ObsFindingDecision, ObsPriorityVuln, ObsScanners } from "../api/observability.ts";
import { expiringSoon, feedWarning, fixFirstCsv, keyParts, matcherStopped, ownersOf, readAt, toCsv, vulnKeys } from "./securityTriage.ts";

const place = (namespace: string, workload: string) => ({ namespace, workload, workload_kind: "Deployment", container: "app", image_id: "sha256:a", tag: "1" });
const vuln = (id: string, ...ws: Array<[string, string]>): ObsPriorityVuln => ({ id, severity: "critical", package: "openssl", version: "3.0.1", fixed: "3.0.2", other_versions: 0, images: 1, workloads: ws.map(([n, w]) => place(n, w)), score: 90, reasons: ["Fix available"] });

assert.deepEqual(vulnKeys([vuln("CVE-1", ["apps", "web"], ["apps", "web"], ["jobs", "web"]), vuln("CVE-2", ["apps", "api"])]),
  ["vuln|apps|web|CVE-1", "vuln|jobs|web|CVE-1", "vuln|apps|api|CVE-2"], "one key per workload, duplicates once");

const svc = (service: string, team_id: string, namespace = ""): ObsCatalogService => ({ service, team_id, namespace, tier: "", repository_url: "", runbook_url: "", description: "", updated_by: "", updated_at: "", environment: "" } as ObsCatalogService);
const teams = new Map([["t1", "Payments"], ["t2", "Platform"]]);
assert.deepEqual(ownersOf([place("apps", "web"), place("apps", "api"), place("apps", "nobody")], [svc("web", "t2", "apps"), svc("api", "t1"), svc("web", "t1", "other")], teams), ["Payments", "Platform"]);

const now = Date.parse("2026-12-07T00:00:00Z");
const scan = (vulndb_at: string | null, matched_at: string | null, images = 3) => ({ vulndb_at, matched_at, images } as ObsScanners);
assert.equal(feedWarning(scan("2026-12-06T12:00:00Z", "2026-12-06T23:30:00Z"), now), "", "fresh");
assert.match(feedWarning(scan("2026-12-01T00:00:00Z", "2026-12-06T23:30:00Z"), now), /6 days ago/);
assert.match(feedWarning(scan("2026-12-06T12:00:00Z", "2026-12-06T18:00:00Z"), now), /6 hours ago/);
assert.equal(feedWarning(scan(null, null, 0), now), "", "nothing scanned is said elsewhere");
// A stopped matcher: every matcher read is empty (images 0), and only its last match says so.
const stoppedScan = { vulndb_at: null, matched_at: null, last_match_at: "2026-12-01T12:00:00Z", images: 0 } as ObsScanners;
assert.deepEqual(matcherStopped(stoppedScan, now), { at: "2026-12-01T12:00:00Z", days: 5 });
assert.match(feedWarning(stoppedScan, now), /last ran on 1 Dec \(5 days ago\).*missing/);
assert.equal(matcherStopped({ ...stoppedScan, last_match_at: "2026-12-06T23:00:00Z" }, now), null, "within two hours it is only between runs");
assert.equal(matcherStopped(scan("2026-12-06T12:00:00Z", "2026-12-06T23:30:00Z"), now), null, "matching");
assert.equal(matcherStopped(scan(null, null, 0), now), null, "never matched is not stopped");
// An answer kept for 5 hours: its scans were fresh when it was read, and only a newer one can say otherwise.
const kept = scan("2026-12-06T12:00:00Z", "2026-12-06T18:50:00Z");
assert.notEqual(matcherStopped(kept, now), null, "by the clock it stopped");
assert.equal(matcherStopped(kept, readAt("2026-12-06T19:00:00Z", now)), null);
assert.equal(feedWarning(kept, readAt("2026-12-06T19:00:00Z", now)), "");
assert.equal(readAt("2026-12-07T01:00:00Z", now), now, "a browser clock that runs behind");
assert.equal(readAt("", now), now);

const d = (key: string, status: ObsFindingDecision["status"], expires_at?: string): ObsFindingDecision => ({ key, status, reason: "r", expires_at, updated_by: "me", updated_at: "" });
assert.deepEqual(expiringSoon([d("a", "accepted", "2026-12-30T00:00:00Z"), d("b", "accepted", "2026-12-10T00:00:00Z"), d("c", "accepted", "2026-12-01T00:00:00Z"), d("e", "resolved")], now).map((x) => x.key), ["c", "b"]);

assert.deepEqual(keyParts("control||admin-binding|C-0035"), { kind: "control", namespace: "", workload: "admin-binding", id: "C-0035" });

assert.equal(toCsv([["a,b", 'say "hi"', "=cmd()", 3]]), '"a,b","say ""hi""",\'=cmd(),3\r\n', "quotes, and no formulas");
const csv = fixFirstCsv([{ ...vuln("CVE-1", ["apps", "web"]), exposed: "internet" }]).split("\r\n");
assert.equal(csv[0].split(",")[8], "exposed");
assert.match(csv[1], /^1,CVE-1,critical,openssl,3\.0\.1,3\.0\.2,,,internet,Fix available,1,apps\/web$/);

