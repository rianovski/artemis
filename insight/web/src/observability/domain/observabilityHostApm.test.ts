import assert from "node:assert/strict";
import { test } from "node:test";
import type { ObsAgentCluster, ObsAgentHost } from "../api/observability.ts";
import { hostApmGroup, hostApmState } from "./observabilityHostApm.ts";

const host = (name: string, apm?: ObsAgentHost["apm"]) => ({ name, apm }) as ObsAgentHost;

test("rows merge a group's hosts and carry its choice", () => {
  const group = {
    cluster: "iis", host_apm: { TelephonyApi: { on: true } },
    hosts: [
      host("web01", [{ kind: "pool", name: "TelephonyApi", lang: "dotnet", on: true }, { kind: "pool", name: "DefaultAppPool", on: false }]),
      host("web02", [{ kind: "pool", name: "TelephonyApi", lang: "dotnet", on: false, error: "GAC failed" }]),
      host("old01"),
    ],
  } as unknown as ObsAgentCluster;
  const { rows, older } = hostApmGroup(group);
  assert.deepEqual(older, ["old01"]);
  assert.deepEqual(rows.map((r) => r.name), ["DefaultAppPool", "TelephonyApi"]);
  const api = rows[1];
  assert.deepEqual([api.hosts, api.traced, api.choice?.on], [["web01", "web02"], ["web01"], true]);
  assert.equal(hostApmState(api).tone, "bad");
  assert.equal(hostApmState(rows[0]).text, "Off");
});

test("states read as the hosts follow", () => {
  const row = { name: "a", kind: "pool" as const, lang: "", hosts: ["x", "y"], traced: ["x"], errors: [] };
  assert.equal(hostApmState({ ...row, choice: { on: true } }).text, "Turning on: 1 of 2");
  assert.equal(hostApmState({ ...row, choice: { on: false } }).tone, "waiting");
  assert.equal(hostApmState({ ...row, traced: ["x", "y"] }).text, "Traced on all 2");
});

test("search, sort and pages", async () => {
  const { hostApmView, pageNumbers } = await import("./observabilityHostApm.ts");
  const row = (name: string, hosts: string[], traced: string[] = [], error = false) =>
    ({ name, kind: "pool" as const, lang: "dotnet", hosts, traced, errors: error ? [{ host: hosts[0], error: "x" }] : [] });
  const rows = [row("Pool10", ["a"]), row("pool2", ["a", "b"], ["a", "b"]), row("Broken", ["a"], [], true), row("Communication-Layers.QA", ["a"])];
  assert.deepEqual(hostApmView(rows, "", "status").map((r) => r.name), ["Broken", "pool2", "Communication-Layers.QA", "Pool10"]);
  assert.deepEqual(hostApmView(rows, "", "name").map((r) => r.name), ["Broken", "Communication-Layers.QA", "pool2", "Pool10"]);
  assert.deepEqual(hostApmView(rows, "", "servers")[0].name, "pool2");
  assert.deepEqual(hostApmView(rows, "COMM", "name").map((r) => r.name), ["Communication-Layers.QA"]);
  assert.deepEqual(pageNumbers(1, 3), [1, 2, 3]);
  assert.deepEqual(pageNumbers(1, 33), [1, 2, 3, 4, 5, "gap", 33]);
  assert.deepEqual(pageNumbers(17, 33), [1, "gap", 16, 17, 18, "gap", 33]);
  assert.deepEqual(pageNumbers(32, 33), [1, "gap", 29, 30, 31, 32, 33]);
});
