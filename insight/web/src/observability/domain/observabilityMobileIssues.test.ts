import assert from "node:assert/strict";
import { aroundRange, mobileIssueBadges, mobileIssueCounts, mobileIssueSeed, mobileIssueTitle, sortMobileIssues } from "./observabilityMobileIssues.ts";
import type { ObsMobileIssue } from "../api/observability.ts";

const issue = (over: Partial<ObsMobileIssue> = {}): ObsMobileIssue => ({
  id: "mobile:0123456789ab", app: "orders", kind: "crash", type: "IllegalStateException", message: "Order <n> empty", frame: "com.acme.Cart.total",
  count: 4, sessions: 3, users: 2, first_seen: "2026-11-12T08:00:00Z", last_seen: "2026-11-12T09:00:00Z", first_version: "2.1", latest_version: "2.1",
  status: "open", points: [], ...over,
});

{
  assert.equal(mobileIssueTitle(issue()), "IllegalStateException");
  assert.equal(mobileIssueTitle(issue({ type: "", kind: "anr" })), "ANR", "no type: the kind names it");
  assert.deepEqual(mobileIssueBadges(issue({ new_in: "2.1" })).map((b) => b.text), ["New in 2.1"]);
  assert.deepEqual(mobileIssueBadges(issue({ regressed_in: "2.2", frame: "ArtemisMobile.Capturer.walk" })).map((b) => b.text), ["Regressed in 2.2", "In the Artemis SDK"]);
}

{
  assert.deepEqual(mobileIssueCounts([issue(), issue({ status: "resolved" }), issue()]), { open: 2, ignored: 0, resolved: 1 });
  const sorted = sortMobileIssues([issue({ id: "a", users: null, sessions: 9 }), issue({ id: "b", users: 1, sessions: 1 }), issue({ id: "c", users: 5 })]);
  assert.deepEqual(sorted.map((i) => i.id), ["c", "b", "a"], "people first; an app that names nobody follows");
}

{
  const at = Date.UTC(2026, 10, 12, 9) / 1000;
  assert.equal(aroundRange("2026-11-12T09:00:00Z", 5), `abs:${at - 300}-${at + 300}`);
  const seed = mobileIssueSeed(issue({ regressed_in: "2.2" }));
  assert.equal(seed.service, "orders");
  assert.equal(seed.title, "orders: IllegalStateException – Order <n> empty");
  assert.match(seed.detail, /3 sessions, 2 people/);
  assert.match(seed.detail, /Came back after it was resolved, in 2\.2/);
  assert.doesNotMatch(mobileIssueSeed(issue({ users: null })).detail, /people/, "no people when the app names nobody");
}
