import assert from "node:assert/strict";
import { browserFamily, systemFamily, vitalPosition } from "./webVitals.ts";

const near = (a: number | null, b: number) => assert.ok(a !== null && Math.abs(a - b) < 0.01, `${a} ≈ ${b}`);

near(vitalPosition("LCP", 2500), 100 / 3);
near(vitalPosition("LCP", 4000), 200 / 3);
near(vitalPosition("lcp", 1250), 100 / 6);
near(vitalPosition("INP", 350), 50);
near(vitalPosition("CLS", 0.05), 100 / 6);
assert.equal(vitalPosition("LCP", 99_000), 100, "poor runs out at the end of the meter");
assert.equal(vitalPosition("LCP", null), null);
assert.equal(vitalPosition("XYZ", 3), null, "an unknown vital has no meter");

assert.equal(browserFamily("Chrome 131"), "chrome");
assert.equal(browserFamily("Microsoft Edge 130"), "edge", "Edge says Chrome too, but is Edge");
assert.equal(browserFamily("Mobile Safari 17"), "safari");
assert.equal(browserFamily("Samsung Internet"), "samsung");
assert.equal(browserFamily("curl"), "other");
assert.equal(systemFamily("Windows 11"), "windows");
assert.equal(systemFamily("Mac OS X 14"), "macos");
assert.equal(systemFamily("iOS 17.4"), "ios", "iOS before macOS: both may say Mac");
assert.equal(systemFamily("Android 14"), "android");
assert.equal(systemFamily("Ubuntu"), "linux");
