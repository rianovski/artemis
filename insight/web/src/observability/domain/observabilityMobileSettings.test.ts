import assert from "node:assert/strict";
import { bandInputsOf, bandsFromInputs, emptyConfig, journeyKey, journeysFromText, journeysToText, rateOf, rateText } from "./observabilityMobileSettings.ts";

const text = "Checkout: Add to cart = AddItem, AddItemV2 > SubmitPayment\nSign in: Login";
const parsed = journeysFromText(text);
assert.equal(parsed.error, undefined);
assert.deepEqual(parsed.journeys[0], { key: "checkout", name: "Checkout", steps: [
  { name: "Add to cart", operations: ["AddItem", "AddItemV2"] }, { name: "SubmitPayment", operations: ["SubmitPayment"] }] });
assert.equal(parsed.journeys[1]!.key, "sign_in");
assert.equal(journeysToText(parsed.journeys), text, "the text round-trips");
assert.match(journeysFromText("no colon here").error ?? "", /Line 1/);
assert.match(journeysFromText("A: Step = not valid").error ?? "", /not an operation/);
assert.match(journeysFromText("A: x >  > y").error ?? "", /empty/);
assert.deepEqual(journeysFromText("A: X\nA: Y").journeys.map((j) => j.key), ["a", "a_2"], "a repeated name gets its own key");
assert.equal(journeyKey("  !!  "), "journey");
assert.equal(rateOf(""), undefined);
assert.equal(rateOf("25%"), 0.25);
assert.ok(Number.isNaN(rateOf("120")!));
assert.equal(rateText(0.125), "12.5");
assert.ok(emptyConfig({}));
assert.ok(!emptyConfig({ disabled: true }));

// Vital bands are checked against the defaults they leave in place.
{
  const defs = [
    { key: "ttid_cold", label: "Cold start", unit: "ms" as const, about: "", good: 2000, poor: 5000 },
    { key: "slow_frames", label: "Slow frames", unit: "percent" as const, about: "", good: 5, poor: 20 },
    { key: "memory", label: "Memory", unit: "mb" as const, about: "" },
  ];
  assert.deepEqual(bandsFromInputs(defs, {}), {});
  assert.deepEqual(bandsFromInputs(defs, { ttid_cold: { good: "", poor: "3000" } }), { bands: { ttid_cold: { poor: 3000 } } });
  assert.match(bandsFromInputs(defs, { ttid_cold: { good: "6000", poor: "" } }).error ?? "", /below poor/);
  assert.match(bandsFromInputs(defs, { slow_frames: { good: "", poor: "120" } }).error ?? "", /0 to 100/);
  assert.match(bandsFromInputs(defs, { ttid_cold: { good: "x", poor: "" } }).error ?? "", /must be a number/);
  assert.deepEqual(bandsFromInputs(defs, { memory: { good: "1", poor: "2" } }), {}, "memory has no band");
  assert.deepEqual(bandInputsOf({ ttid_cold: { poor: 3000 } }), { ttid_cold: { good: "", poor: "3000" } });
}
