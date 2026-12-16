import assert from "node:assert/strict";
import { test } from "node:test";
import type { ObsAgentCluster, ObsWorkspace } from "../api/observability.ts";
import { apmByPlatform, apmPlatformFor, apmProjectOptions, apmScope, apmWorkspaceOptions, inApmScope, isHostGroup, linuxApmValue, linuxInstallCommand, linuxOfflineCommand, windowsInstallCommand, windowsOfflineCommand } from "./observabilityHosts.ts";

test("host groups are told apart from clusters", () => {
  assert.equal(isHostGroup({ platform: "hosts" } as ObsAgentCluster), true);
  assert.equal(isHostGroup({ platform: "kubernetes" } as ObsAgentCluster), false);
  assert.equal(isHostGroup({} as ObsAgentCluster), false);
});

test("the offline Linux command installs the package's agent with the group's token", () => {
  const command = linuxOfflineCommand("demo-shop-vm", "aet_x", "", "production", "v0.19.0");
  assert.match(command, /tar -xzf artemis-sensor-linux-v0\.19\.0\.tar\.gz -C artemis-sensor/);
  assert.match(command, /sudo \.\/artemis-sensor\/install\.sh --cluster demo-shop-vm --project demo-shop-vm --env production/);
  assert.match(command, /--token aet_x$/);
});

test("the offline Windows command runs install.ps1 with the group, project and token", () => {
  const command = windowsOfflineCommand("iis", "aet_y", "demo-shop", "sit", "");
  assert.match(command, /artemis-sensor-windows-<version>\.tar\.gz/);
  assert.match(command, /install\.ps1 -Group iis -Project demo-shop -Env sit -Token aet_y$/);
});

test("the one-line commands fetch the bootstrap from Artemis Insight", () => {
  const linux = linuxInstallCommand("https://console.example", "web-vm", "aet_z", "", "production");
  assert.equal(linux, "curl -fsSL https://console.example/api/public/artemis/install.sh | sudo sh -s -- --token aet_z --cluster web-vm --project web-vm --env production");
  const windows = windowsInstallCommand("https://console.example", "iis", "aet_w", "demo-shop", "sit");
  assert.match(windows, /irm https:\/\/console\.example\/api\/public\/artemis\/install\.ps1\)\)\) -Token aet_w -Group iis -Project demo-shop -Env sit$/);
});

test("the install line can turn APM on", () => {
  assert.match(windowsInstallCommand("https://o", "iis", "aet_w", "p", "sit", "all"), / -Env sit -Apm all$/);
  assert.doesNotMatch(windowsInstallCommand("https://o", "iis", "aet_w", "p", "sit"), /-Apm/);
  assert.match(windowsOfflineCommand("iis", "aet_w", "p", "sit", "v1", "all"), /-Token aet_w -Apm all$/);
  assert.equal(linuxApmValue("orders.service=java, billing=nodejs  bad;rm=java x=ruby"), "orders.service=java,billing=nodejs");
  assert.match(linuxInstallCommand("https://o", "vm", "aet_z", "", "prod", "orders.service=java"), / --apm orders.service=java$/);
  assert.doesNotMatch(linuxInstallCommand("https://o", "vm", "aet_z", "", "prod", "x=ruby"), /--apm/);
});

test("APM tab splits clusters into Kubernetes, Linux and Windows", () => {
  const k = { cluster: "k3s", platform: "k3s" } as ObsAgentCluster;
  const lin = { cluster: "vms", platform: "hosts", desired_state: "run", hosts: [{ os: "linux" }] } as unknown as ObsAgentCluster;
  const win = { cluster: "iis", platform: "hosts", desired_state: "run", hosts: [{ os: "linux" }, { os: "windows" }] } as unknown as ObsAgentCluster;
  const removed = { cluster: "old", platform: "hosts", desired_state: "remove", hosts: [{ os: "windows" }] } as unknown as ObsAgentCluster;
  const by = apmByPlatform([k, lin, win, removed]);
  assert.deepEqual(by.kubernetes.map((c) => c.cluster), ["k3s"]);
  assert.deepEqual(by.linux.map((c) => c.cluster), ["vms"]);
  assert.deepEqual(by.windows.map((c) => c.cluster), ["iis"]);
  assert.equal(apmPlatformFor("windows", by), "windows");
  assert.equal(apmPlatformFor("bogus", by), "kubernetes");
  assert.equal(apmPlatformFor(null, { kubernetes: [], linux: [], windows: [win] }), "windows");
});

test("APM workspace and project choice narrows clusters and namespaces", () => {
  const list = [
    { cluster: "k3s", project: "pay", namespaces: ["pay", "pay-jobs"], workspace_id: 1, workspace_name: "DemoShop", project_id: 10, project_name: "Payments", kind: "agent" },
    { cluster: "k3s", project: "web", namespaces: ["web"], workspace_id: 2, workspace_name: "Acme", project_id: 20, project_name: "Web", kind: "agent" },
    { cluster: "vms", project: "vms", namespaces: [], workspace_id: 1, workspace_name: "DemoShop", project_id: 11, project_name: "Core VMs", kind: "agent", platform: "linux" },
    { cluster: "rum", project: "site", namespaces: [], workspace_id: 1, workspace_name: "DemoShop", project_id: 12, project_name: "Site", kind: "web" },
  ] as unknown as ObsWorkspace[];
  assert.deepEqual(apmWorkspaceOptions(list).map((w) => w.name), ["Acme", "DemoShop"]);
  assert.deepEqual(apmProjectOptions(list, 1, "kubernetes").map((p) => p.name), ["Payments"]);
  assert.deepEqual(apmProjectOptions(list, 1, "linux").map((p) => p.name), ["Core VMs"]);
  assert.equal(apmScope(list, { workspace: 0, project: 0 }), null);
  const ws = apmScope(list, { workspace: 1, project: 0 })!;
  assert.deepEqual([...ws.keys()].sort(), ["k3s", "vms"]);
  assert.deepEqual(ws.get("k3s"), ["pay", "pay-jobs"]);
  assert.equal(ws.get("vms"), null);
  assert.equal(inApmScope(ws, "rum"), false);
  assert.deepEqual(apmScope(list, { workspace: 0, project: 20 })!.get("k3s"), ["web"]);
});
