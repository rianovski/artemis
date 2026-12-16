import assert from "node:assert/strict";
import { hasTerm, mobileSuggestions, narrowTo, previousLabel, shareDelta } from "./observabilityMobileFilter.ts";

{
  assert.equal(narrowTo("", "version", "2.4.1"), "version:2.4.1");
  assert.equal(narrowTo("version:2.4.0 os:iOS", "version", "2.4.1"), "os:iOS version:2.4.1", "a click replaces the key's other values");
  assert.equal(narrowTo("os:iOS version:2.4.1", "version", "2.4.1"), "os:iOS", "a second click removes it");
  assert.equal(narrowTo("timeout", "user.name", "Budi Santoso"), `user.name:"Budi Santoso" timeout`, "values with spaces are quoted");
  assert.ok(hasTerm("os:iOS -version:1", "os", "iOS"));
  assert.ok(!hasTerm("os:iOS -version:1", "version", "1"), "an exclusion is not the value chosen");
}

{
  assert.deepEqual(shareDelta(.98, .995), { arrow: "▼", text: "1.5 pts", tone: "worse" });
  assert.deepEqual(shareDelta(1, .9), { arrow: "▲", text: "10 pts", tone: "better" });
  assert.equal(shareDelta(.9995, .9996)?.tone, "flat");
  assert.equal(shareDelta(null, .9), null);
}

{
  const s = mobileSuggestions([{ key: "version", label: "Version", measure: "sessions", values: [{ value: "2.0", count: 3 }] }]);
  assert.deepEqual(s.version, ["2.0"]);
  assert.ok(s.kind.includes("crash") && "user" in s, "the other keys are offered too");
  assert.equal(previousLabel("24h"), "previous 24 hours");
  assert.equal(previousLabel("1h"), "previous 1 hour");
  assert.equal(previousLabel("abs:1-2"), "previous period");
}
