// Web Vitals as a three-band meter: Google's good / needs-improvement / poor
// limits, where the p75 sits on that scale, and a sentence saying what the
// vital measures. Also names the browser or OS family a RUM row reports.

export interface VitalScale { good: number; poor: number; unit: "ms" | ""; what: string }

export const VITAL_SCALES: Record<string, VitalScale> = {
  LCP: { good: 2500, poor: 4000, unit: "ms", what: "Largest Contentful Paint: when the main content shows" },
  INP: { good: 200, poor: 500, unit: "ms", what: "Interaction to Next Paint: how fast the page answers a tap or key" },
  CLS: { good: 0.1, poor: 0.25, unit: "", what: "Cumulative Layout Shift: how much the page jumps while loading" },
  FCP: { good: 1800, poor: 3000, unit: "ms", what: "First Contentful Paint: when anything first shows" },
  TTFB: { good: 800, poor: 1800, unit: "ms", what: "Time to First Byte: how long the server takes to answer" },
  FID: { good: 100, poor: 300, unit: "ms", what: "First Input Delay: the wait before the first tap is handled" },
};

/**
 * Where a value sits on its meter, 0–100. The good band fills the first third,
 * needs-improvement the second and poor the last, so the marker reads the
 * same way for every vital whatever its unit. Poor runs out at twice its limit.
 */
export function vitalPosition(name: string, value: number | null): number | null {
  const scale = VITAL_SCALES[name.toUpperCase()];
  if (!scale || value === null || !Number.isFinite(value)) return null;
  const third = 100 / 3;
  if (value <= scale.good) return (Math.max(0, value) / scale.good) * third;
  if (value <= scale.poor) return third + ((value - scale.good) / (scale.poor - scale.good)) * third;
  return Math.min(100, 2 * third + ((value - scale.poor) / scale.poor) * third);
}

export type BrowserFamily = "chrome" | "safari" | "firefox" | "edge" | "opera" | "samsung" | "other";
export type SystemFamily = "windows" | "macos" | "ios" | "android" | "linux" | "chromeos" | "other";

export function browserFamily(name: string): BrowserFamily {
  const n = name.toLowerCase();
  if (n.includes("edge") || n.includes("edg/")) return "edge";
  if (n.includes("opera") || n.includes("opr")) return "opera";
  if (n.includes("samsung")) return "samsung";
  if (n.includes("firefox") || n.includes("fxios")) return "firefox";
  if (n.includes("chrome") || n.includes("chromium") || n.includes("crios")) return "chrome";
  if (n.includes("safari")) return "safari";
  return "other";
}

export function systemFamily(name: string): SystemFamily {
  const n = name.toLowerCase();
  if (n.includes("windows")) return "windows";
  if (n.includes("ios") || n.includes("iphone") || n.includes("ipad")) return "ios";
  if (n.includes("mac") || n.includes("os x")) return "macos";
  if (n.includes("android")) return "android";
  if (n.includes("chrome os") || n.includes("chromeos") || n.includes("cros")) return "chromeos";
  if (n.includes("linux") || n.includes("ubuntu")) return "linux";
  return "other";
}
