import assert from "node:assert/strict";
import { ALL_TABS, SUB_TABS, TAB_GROUPS, groupOfView, issueBadges, navTab, viewDirection, viewIssueBadges, type Tab } from "./observabilityNav.ts";

const issue = (severity: "critical" | "warning" | "info", ...views: string[]) => ({ severity, signals: views.map((view) => ({ source: "s", severity, title: "t", detail: "", view })) });

{ // every view id keeps working and maps to its item
  assert.equal(navTab("hostmap"), "hosts");
  assert.equal(navTab("usm"), "overview");
  assert.equal(navTab("watchdog"), "events");
  assert.equal(navTab("db-queries"), "databases");
  assert.equal(navTab("rum-explorer"), "rum");
  assert.equal(navTab("containermap"), "workloads");
  assert.equal(navTab("traces"), "traces");
  for (const item of Object.keys(SUB_TABS) as Tab[]) {
    assert.ok(TAB_GROUPS.some((g) => g.tabs.some(([id]) => id === item)), `${item} is a menu row`);
    assert.equal(SUB_TABS[item]![0][0], item);
  }
  assert.ok(ALL_TABS.has("instrument"));
  assert.ok(!TAB_GROUPS.some((g) => g.tabs.some(([id]) => id === "instrument" || id === "usm" || id === "hostmap")));
  assert.equal(groupOfView(TAB_GROUPS, "instrument")?.label, "APM");
  assert.equal(groupOfView(TAB_GROUPS, "hostmap")?.label, "Infrastructure");
}

{ // badges: Home counts critical and warning issues, groups count issues once
  const badges = issueBadges(TAB_GROUPS, [issue("critical", "monitors", "events", "watchdog"), issue("warning", "hostmap", "hosts"), issue("info", "monitors"), issue("warning", "agents")]);
  assert.deepEqual(badges.get("Home"), { count: 3, tone: "bad" });
  assert.deepEqual(badges.get("Events"), { count: 1, tone: "bad" });
  assert.deepEqual(badges.get("Monitors"), { count: 1, tone: "bad" });
  assert.deepEqual(badges.get("Infrastructure"), { count: 1, tone: "warn" });
  assert.equal(badges.get("APM"), undefined);
  assert.equal(issueBadges(TAB_GROUPS, null).size, 0);
}

{ // view tabs: each view counts the issues pointing at it (a sub-view as its view), so Infrastructure says Kubernetes, not Hosts
  const badges = viewIssueBadges([issue("warning", "kubernetes"), issue("critical", "kubernetes", "workloads"), issue("warning", "hostmap", "hosts"), issue("info", "hosts"), issue("warning", "agents", "home")]);
  assert.deepEqual(badges.get("kubernetes"), { count: 2, tone: "bad" });
  assert.deepEqual(badges.get("workloads"), { count: 1, tone: "bad" });
  assert.deepEqual(badges.get("hosts"), { count: 1, tone: "warn" });
  assert.equal(badges.get("hostmap" as Tab), undefined);
  assert.equal(badges.get("home"), undefined);
  assert.equal(badges.size, 3);
  assert.equal(viewIssueBadges(null).size, 0);
}

{ // a view further along its tab row comes from the right, an earlier one from the left
  assert.equal(viewDirection(TAB_GROUPS, "overview", "traces"), 1);
  assert.equal(viewDirection(TAB_GROUPS, "traces", "overview"), -1);
  // A sub-view sits just after its parent, before the next item.
  assert.equal(viewDirection(TAB_GROUPS, "overview", "catalog"), 1);
  assert.equal(viewDirection(TAB_GROUPS, "catalog", "map"), 1);
  assert.equal(viewDirection(TAB_GROUPS, "hostmap", "hosts"), -1);
  // Another group, or the same view, rises in place.
  assert.equal(viewDirection(TAB_GROUPS, "overview", "hosts"), 0);
  assert.equal(viewDirection(TAB_GROUPS, "traces", "traces"), 0);
}
