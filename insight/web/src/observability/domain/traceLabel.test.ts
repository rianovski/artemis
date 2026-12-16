import assert from "node:assert/strict";
import { traceLabel } from "./traceLabel.ts";

assert.equal(traceLabel({ root_name: "GET", span_name: "GET", route: "/[carCategory]/[productCode]" }), "GET /[carCategory]/[productCode]");
assert.equal(traceLabel({ root_name: "GET", span_name: "GET /api/orders", route: "/api/orders" }), "GET /api/orders", "a name that already holds the route is kept");
assert.equal(traceLabel({ root_name: "POST", span_name: "pg.query" }), "pg.query", "the failing span's own name when it says more");
assert.equal(traceLabel({ root_name: "GET /health" }), "GET /health", "an older server sends no span");
assert.equal(traceLabel({ root_name: "" }), "-");
