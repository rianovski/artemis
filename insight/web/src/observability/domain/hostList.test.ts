import assert from "node:assert/strict";
import type { ObsHost } from "../api/observability.ts";
import { groupHosts, hostHealth, sortHosts } from "./hostList.ts";

const h = (node: string, cpu: number | null, memory: number | null, disk: number | null = 10, pods = 1): ObsHost => ({ node, cpu_pct: cpu, memory_pct: memory, disk_pct: disk, pods, cores: 4, memory_total_bytes: null, load1: null, net_rx_bytes_per_sec: null, net_tx_bytes_per_sec: null, tcp_retrans_pct: null, uptime_seconds: null, kernel: "" });

assert.equal(hostHealth(h("a", 10, 20, 95)), "bad", "a full disk is enough");
assert.equal(hostHealth(h("a", 80, 20)), "warn");
assert.equal(hostHealth(h("a", null, null)), "idle");
const list = [h("calm", 20, 30), h("hot", 95, 40), h("busy", 60, 40), h("quiet", null, null), h("warm", 78, 10)];
assert.deepEqual(sortHosts(list).map((x) => x.node), ["hot", "warm", "busy", "calm", "quiet"], "worst first, then busiest");
assert.deepEqual(sortHosts(list, "cpu", 1).map((x) => x.node), ["calm", "busy", "warm", "hot", "quiet"], "no data stays last ascending too");
assert.deepEqual(sortHosts(list, "name", 1).map((x) => x.node), ["busy", "calm", "hot", "quiet", "warm"]);

const pooled = [h("aks-web-1-vmss0", 20, 40, 10, 3), h("aks-db-1-vmss0", 50, 92, 10, 2), h("aks-web-1-vmss1", 40, null, 10, 5)];
const groups = groupHosts(pooled, (x) => x.node.split("-")[1]);
assert.deepEqual(groups.map((g) => g.key), ["db", "web"], "the group holding a critical host leads");
assert.deepEqual(groups[1].hosts.map((x) => x.node), ["aks-web-1-vmss0", "aks-web-1-vmss1"], "a group keeps the list's order");
assert.equal(groups[1].cpuPct, 30);
assert.equal(groups[1].memoryPct, 40, "a host with no memory reading is left out of the average");
assert.equal(groups[1].pods, 8);
assert.equal(groups[0].health, "bad");

// TCP retransmits sort like any other column, hosts without the reading last.
const withRetrans = [h("a", 1, 1), h("b", 1, 1), h("c", 1, 1)].map((x, i) => ({ ...x, tcp_retrans_pct: [0.4, null, 2.1][i] }));
assert.deepEqual(sortHosts(withRetrans, "retrans", -1).map((x) => x.node), ["c", "a", "b"]);
assert.deepEqual(sortHosts(withRetrans, "retrans", 1).map((x) => x.node), ["a", "c", "b"]);
