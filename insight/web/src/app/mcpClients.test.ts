import assert from "node:assert/strict";
import test from "node:test";
import { expiryText, mcpClients, usedText } from "./mcpClients.ts";

const now = Date.parse("2026-12-22T12:00:00Z");

test("files never carry the token itself, the terminal command does", () => {
  const clients = Object.fromEntries(mcpClients("https://insight.example.com", "artemis_mcp_abc").map((c) => [c.id, c.code]));
  assert.match(clients.claude, /Bearer artemis_mcp_abc/);
  for (const id of ["cursor", "vscode"]) assert.ok(!clients[id].includes("artemis_mcp_abc"));
  assert.equal(JSON.parse(clients.cursor).mcpServers.artemis.url, "https://insight.example.com/api/mcp");
  assert.equal(JSON.parse(clients.vscode).servers.artemis.url, "https://insight.example.com/api/mcp");
});

test("without a token the setup shows where it goes", () => {
  assert.match(mcpClients("https://x.example")[0].code, /<your access token>/);
});

test("expiry and last use read as time from now", () => {
  assert.deepEqual(expiryText("2027-01-21T12:00:00Z", now), { text: "Expires in 30 days", soon: false });
  assert.deepEqual(expiryText("2026-12-23T01:00:00Z", now), { text: "Expires within a day", soon: true });
  assert.equal(expiryText("2026-12-22T11:00:00Z", now).text, "Expired");
  assert.equal(usedText(null, now), "Never used");
  assert.equal(usedText("2026-12-22T11:59:00Z", now), "Used just now");
  assert.equal(usedText("2026-12-22T11:00:00Z", now), "Used 1 hour ago");
  assert.equal(usedText("2026-12-19T11:00:00Z", now), "Used 3 days ago");
});
