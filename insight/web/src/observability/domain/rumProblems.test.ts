import assert from "node:assert/strict";
import type { ObsRumProblem } from "../api/observability.ts";
import { hitShare, problemPlace } from "./rumProblems.ts";

const problem = (p: Partial<ObsRumProblem>): ObsRumProblem => ({ kind: "exception", app: "shop", name: "x", count: 20, sessions: 10, first_seen: "", last_seen: "", pages: [], browsers: [], points: [], ...p });
const visitors = [{ name: "Chrome", count: 80 }, { name: "Safari", count: 20 }];

assert.equal(problemPlace(problem({ browsers: [{ name: "Safari", count: 9 }] }), visitors), "90% in Safari, which 20% of visitors use");
assert.equal(problemPlace(problem({ browsers: [{ name: "Chrome", count: 9 }] }), visitors), "", "most visitors use Chrome anyway");
assert.equal(problemPlace(problem({ sessions: 2, browsers: [{ name: "Safari", count: 2 }] }), visitors), "", "two visitors prove nothing");
assert.equal(problemPlace(problem({ pages: [{ name: "/cart", count: 16 }] }), visitors), "Mostly on /cart");
assert.equal(problemPlace(problem({ pages: [{ name: "/cart", count: 20 }] }), visitors), "Only on /cart");
assert.equal(problemPlace(problem({ pages: [{ name: "/cart", count: 8 }] }), visitors), "");
assert.equal(hitShare(problem({}), 200), 5);
assert.equal(hitShare(problem({ sessions: 0 }), 200), null);
