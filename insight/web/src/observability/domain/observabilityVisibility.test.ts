import assert from "node:assert/strict";
import { TAB_GROUPS } from "./observabilityNav.ts";
import { groupsForWorkspace, isViewShown, isViewVisible, startView, startViewFor, visibleGroups } from "./observabilityVisibility.ts";

const ARTEMIS_GROUPS = new Set(["APM", "Infrastructure"]);

{ // a list of APM and Infrastructure shows their rows, sub-tabs and hidden views
  for (const view of ["overview", "catalog", "scorecards", "usm", "map", "traces", "errors", "slos", "instrument", "hosts", "hostmap", "workloads", "containermap", "kubernetes", "network"]) {
    assert.ok(isViewVisible(view, ARTEMIS_GROUPS), view);
  }
}

{ // everything else is built but hidden
  for (const view of ["home", "logs", "monitors", "events", "watchdog", "explorer", "dashboards", "rum", "mobile", "security", "siem", "databases", "azure", "nonsense"]) {
    assert.equal(isViewVisible(view, ARTEMIS_GROUPS), false, view);
  }
}

{ // the menu keeps only visible groups, in order, and opens on the first view
  assert.deepEqual(visibleGroups(TAB_GROUPS, ARTEMIS_GROUPS).map((g) => g.label), ["APM", "Infrastructure"]);
  assert.equal(startView(ARTEMIS_GROUPS), "overview");
}

{ // without a list everything shows, as in Artemis Insight
  assert.ok(isViewVisible("logs", undefined));
  assert.equal(visibleGroups(TAB_GROUPS, undefined).length, TAB_GROUPS.length);
  assert.equal(startView(undefined), "home");
}

{ // a group of hosts has no Kubernetes; Windows Servers also lose what only a Linux agent sends
  const linux = { kind: "agent", platform: "linux", cluster: "erp-vm" };
  const windows = { kind: "agent", platform: "windows", cluster: "telephony-iis" };
  const k8s = { kind: "agent", cluster: "demo-shop-dev" };
  for (const view of ["hosts", "hostmap", "logs", "traces", "monitors", "dashboards"]) {
    assert.ok(isViewShown(view, undefined, windows), view);
    assert.ok(isViewShown(view, undefined, linux), view);
  }
  assert.equal(isViewShown("kubernetes", undefined, linux), false);
  assert.equal(isViewShown("kubernetes", undefined, windows), false);
  for (const view of ["workloads", "containermap", "processes", "profiling", "security", "databases", "db-queries"]) {
    assert.ok(isViewShown(view, undefined, linux), view);
    assert.equal(isViewShown(view, undefined, windows), false, view);
  }
  assert.ok(isViewShown("kubernetes", undefined, k8s));
  assert.ok(isViewShown("kubernetes", undefined, { cluster: "x", platform: "" }));
  assert.deepEqual(groupsForWorkspace(TAB_GROUPS, undefined, windows).find((g) => g.label === "Infrastructure")!.tabs.map(([id]) => id), ["hosts"]);
  assert.equal(groupsForWorkspace(TAB_GROUPS, undefined, windows).some((g) => g.label === "Security" && g.tabs.some(([id]) => id === "security")), false);
  assert.equal(startViewFor(undefined, windows), "home");
}

console.log("Observability visibility: PASS");

{ // a mobile project shows Mobile Apps only; other projects show everything, Mobile Apps included
  const mobile = { kind: "mobile", cluster: "mobile" };
  const menu = groupsForWorkspace(TAB_GROUPS, undefined, mobile);
  assert.deepEqual(menu.map((g) => [g.label, g.tabs.map(([id]) => id)]), [["User Experience", ["mobile"]]]);
  for (const view of ["home", "overview", "hosts", "logs", "rum", "synthetics", "instrument", "rum-explorer"]) {
    assert.equal(isViewShown(view, undefined, mobile), false, view);
  }
  assert.equal(isViewShown("mobile", undefined, mobile), true);
  assert.equal(startViewFor(undefined, mobile), "mobile");
  // A pair from before projects had a kind counts by its cluster.
  assert.equal(startViewFor(undefined, { cluster: "mobile" }), "mobile");
  // Any other project is unchanged and still has Mobile Apps.
  const agent = { kind: "agent", cluster: "k3s" };
  assert.equal(groupsForWorkspace(TAB_GROUPS, undefined, agent).length, TAB_GROUPS.length);
  assert.equal(isViewShown("mobile", undefined, agent), true);
  assert.equal(isViewShown("overview", undefined, agent), true);
  assert.equal(startViewFor(undefined, agent), "home");
}

{ // an Azure application shows its App Services: APM Performance and Discovered Services, and its Azure page
  const azure = { kind: "azure", cluster: "azure" };
  assert.deepEqual(groupsForWorkspace(TAB_GROUPS, undefined, azure).map((g) => [g.label, g.tabs.map(([id]) => id)]), [["Home", ["home"]], ["APM", ["overview", "traces"]], ["Monitors", ["monitors", "incidents"]], ["Logs", ["logs"]], ["Metrics", ["explorer", "metrics-summary", "dashboards"]], ["Integrations", ["azure"]]]);
  for (const view of ["catalog", "scorecards", "map", "errors", "hosts", "rum", "mobile", "databases", "notebooks", "siem", "security"]) assert.equal(isViewShown(view, undefined, azure), false, view);
  for (const view of ["home", "overview", "usm", "traces", "logs", "explorer", "metrics-summary", "dashboards", "monitors", "azure"]) assert.equal(isViewShown(view, undefined, azure), true, view);
  assert.equal(startViewFor(undefined, azure), "home");
  // Other kinds keep every sub-view of APM.
  assert.equal(isViewShown("catalog", undefined, { kind: "agent", cluster: "k3s" }), true);
}

{ // a host project shows only what its agent sends
  const win = { kind: "agent", platform: "windows", cluster: "iis" }, vm = { kind: "agent", platform: "linux", cluster: "erp" };
  for (const view of ["rum", "mobile", "security", "network", "kubernetes", "processes", "workloads", "databases", "azure"]) assert.equal(isViewShown(view, undefined, win), false, `windows ${view}`);
  for (const view of ["home", "hosts", "logs", "monitors", "traces", "explorer", "synthetics", "siem", "siem-path", "siem-rules"]) assert.equal(isViewShown(view, undefined, win), true, `windows ${view}`);
  for (const view of ["rum", "mobile", "network", "kubernetes", "azure"]) assert.equal(isViewShown(view, undefined, vm), false, `linux ${view}`);
  for (const view of ["processes", "workloads", "security", "siem", "databases", "queues", "profiling", "logs"]) assert.equal(isViewShown(view, undefined, vm), true, `linux ${view}`);
  assert.deepEqual(groupsForWorkspace(TAB_GROUPS, undefined, win).map((g) => g.label), ["Home", "APM", "Infrastructure", "Monitors", "Events", "Logs", "Metrics", "User Experience", "Security"]);
}
