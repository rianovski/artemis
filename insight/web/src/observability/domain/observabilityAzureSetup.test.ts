import assert from "node:assert/strict";
import type { ObsAzure, ObsAzureCatalogItem } from "../api/observability.ts";
import { azureCatalogRows, azureDataState, azureStatus } from "./observabilityAzureSetup.ts";

const item = (id: string, kind: string, name: string, extra: Partial<ObsAzureCatalogItem> = {}): ObsAzureCatalogItem =>
  ({ id, kind, type: kind, name, resource_group: "rg-" + name, subscription_id: "s", subscription: "Sub A", location: "southeastasia", ...extra });

const catalog = [
  item("1", "vm", "zeta"), item("2", "appservice", "orders-api"), item("3", "appservice", "billing-api", { subscription: "Sub B" }),
  item("4", "sql", "orders-db"),
];

{ // checked rows come first, then type and name; the filters combine
  const rows = azureCatalogRows(catalog, { kind: "", subscription: "", q: "", only: false }, new Set(["4"]));
  assert.deepEqual(rows.map((r) => r.id), ["4", "3", "2", "1"]);
  assert.deepEqual(azureCatalogRows(catalog, { kind: "appservice", subscription: "", q: "", only: false }, new Set()).map((r) => r.id), ["3", "2"]);
  assert.deepEqual(azureCatalogRows(catalog, { kind: "", subscription: "Sub B", q: "", only: false }, new Set()).map((r) => r.id), ["3"]);
  assert.deepEqual(azureCatalogRows(catalog, { kind: "", subscription: "", q: "orders RG-ORDERS", only: false }, new Set()).map((r) => r.id), ["2", "4"]);
  assert.deepEqual(azureCatalogRows(catalog, { kind: "", subscription: "", q: "", only: true }, new Set(["1"])).map((r) => r.id), ["1"]);
  // a click does not move rows: order follows what is saved
  assert.deepEqual(azureCatalogRows(catalog, { kind: "", subscription: "", q: "", only: false }, new Set(["1"]), new Set()).map((r) => r.id), ["3", "2", "4", "1"]);
}

{ // a resource reports once any of its values arrived
  const live: ObsAzure = { generated_at: "", kinds: [], subscriptions: [], resources: [
    { id: "a", kind: "vm", name: "a", resource_group: "", subscription: "", values: { cpu: 3 } },
    { id: "b", kind: "vm", name: "b", resource_group: "", subscription: "", values: {} },
  ] };
  assert.equal(azureDataState(live, "a"), "reporting");
  assert.equal(azureDataState(live, "b"), "waiting");
  assert.equal(azureDataState(live, "c"), "waiting");
  assert.equal(azureDataState(null, "a"), null);
}

{ // the Setup card
  assert.equal(azureStatus(null).tone, "info");
  assert.deepEqual(azureStatus(0), { tone: "none", text: "Not set up" });
  assert.deepEqual(azureStatus(1), { tone: "ok", text: "1 resource monitored" });
  assert.deepEqual(azureStatus(1200), { tone: "ok", text: "1,200 resources monitored" });
}
