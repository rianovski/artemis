import assert from "node:assert/strict";
import { test } from "node:test";
import { withBase, withoutBase } from "./basePath.ts";

test("at the root, addresses stay as they are", () => {
  assert.equal(withBase("/users"), "/users");
  assert.equal(withoutBase("/users"), "/users");
  assert.equal(withoutBase("/"), "/");
});

test("under a folder, pages gain and lose it", () => {
  assert.equal(withBase("/observability?view=map", "/demo"), "/demo/observability?view=map");
  assert.equal(withoutBase("/demo/observability", "/demo"), "/observability");
  assert.equal(withoutBase("/demo/", "/demo"), "/");
  assert.equal(withoutBase("/demo", "/demo"), "/");
});

test("a path that only starts like the folder is not inside it", () => {
  assert.equal(withoutBase("/demographics", "/demo"), "/demographics");
});
