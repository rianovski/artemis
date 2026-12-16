import assert from "node:assert/strict";
import test from "node:test";
import type { ObsAgent, ObsAgentCluster } from "../api/observability.ts";
import { withReportingClusters } from "./observabilityAgents.ts";

const cluster = (name: string, platform?: string) => ({ cluster: name, platform, desired_state: "run" }) as ObsAgentCluster;
const agent = (name: string) => ({ cluster: name, name: `${name}-node`, status: "ok", version: "0.20.1", last_seen: "2026-11-30T00:00:00Z" }) as ObsAgent;

test("host groups stay off the Clusters list even while their agents report", () => {
  const rows = withReportingClusters([cluster("aureva-dev", "kubernetes"), cluster("rups-dev", "hosts")], [agent("aureva-dev"), agent("rups-dev")]);
  assert.deepEqual(rows.map((r) => r.cluster), ["aureva-dev"]);
});

test("a reporting cluster nobody enrolled is listed as discovered", () => {
  const rows = withReportingClusters([cluster("aureva-dev")], [agent("handmade")]);
  assert.deepEqual(rows.map((r) => [r.cluster, !!r.discovered]), [["aureva-dev", false], ["handmade", true]]);
});
