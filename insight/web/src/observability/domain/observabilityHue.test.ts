import assert from "node:assert/strict";
import { chartHue, metricHue } from "./observabilityHue.ts";

assert.equal(metricHue("OOMKilled"), "errors");
assert.equal(metricHue("DemoShop SIT"), "count", "a name with 'room' in it is not out of memory");
assert.equal(metricHue("ANRs"), "errors");
assert.equal(metricHue("Scanner"), "count", "'scan' is not an ANR");
assert.equal(chartHue("Duration", "DemoShop SIT"), "latency", "the title decides");
assert.equal(chartHue("Success", "DemoShop SIT"), "count");
assert.equal(chartHue("Value", "error rate"), "errors", "a generic title falls back to the series name");
