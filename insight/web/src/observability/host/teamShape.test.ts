import assert from "node:assert/strict";
import test from "node:test";
import { asTeamDtos, moduleRole } from "./teamShape.ts";

test("Artemis Insight roles map to the module's as the API maps them", () => {
  assert.equal(moduleRole("admin"), "admin");
  assert.equal(moduleRole("operator"), "staff");
  assert.equal(moduleRole("viewer"), "guest");
  assert.equal(moduleRole(undefined), "guest");
  assert.equal(moduleRole("Admin"), "guest");
});

test("teams keep Artemis Insight's id as text, which grants and sessions use", () => {
  assert.deepEqual(asTeamDtos([{ id: "7", name: "Lab" }]), [{ id: "7", name: "Lab", color: "", members: [] }]);
});
