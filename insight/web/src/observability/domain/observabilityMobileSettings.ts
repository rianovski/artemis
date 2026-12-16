// A mobile or web project's own settings (Manage Observability › Keys and
// settings): journeys, user hashing, the R8 pipeline and the SDK's remote
// config. They are data per project, never code about one app.
import type { ObsMobileSettings, ObsMobileJourneyDef, ObsMobileVitalBand, ObsMobileVitalDef } from "../api/observability.ts";

/** Journeys as text, one per line:
 *  "Checkout: Add to cart = AddItem, AddItemV2 > Pay = SubmitPayment".
 *  A step without "=" is one operation named after itself. */
export function journeysToText(journeys: readonly ObsMobileJourneyDef[] | undefined): string {
  return (journeys ?? []).map((j) => `${j.name}: ${j.steps.map((s) =>
    s.operations.length === 1 && s.operations[0] === s.name ? s.name : `${s.name} = ${s.operations.join(", ")}`).join(" > ")}`).join("\n");
}

const OPERATION = /^[A-Za-z_][A-Za-z0-9_]{0,127}$/;

export function journeyKey(name: string): string {
  return name.toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_+|_+$/g, "").slice(0, 40) || "journey";
}

/** Parses journeysToText's format; the error names the first line that is wrong. */
export function journeysFromText(text: string): { journeys: ObsMobileJourneyDef[]; error?: string } {
  const journeys: ObsMobileJourneyDef[] = [];
  const keys = new Set<string>();
  const lines = text.split("\n").map((l) => l.trim()).filter(Boolean);
  for (const [n, line] of lines.entries()) {
    const at = `Line ${n + 1}`;
    const colon = line.indexOf(":");
    if (colon <= 0) return { journeys, error: `${at}: start with the journey's name and a colon.` };
    const name = line.slice(0, colon).trim();
    let key = journeyKey(name);
    for (let i = 2; keys.has(key); i++) key = `${journeyKey(name).slice(0, 36)}_${i}`;
    keys.add(key);
    const steps = [];
    for (const part of line.slice(colon + 1).split(">").map((p) => p.trim())) {
      if (!part) return { journeys, error: `${at}: a step is empty.` };
      const eq = part.indexOf("=");
      const stepName = eq < 0 ? part : part.slice(0, eq).trim();
      const operations = (eq < 0 ? part : part.slice(eq + 1)).split(",").map((o) => o.trim()).filter(Boolean);
      const bad = operations.find((o) => !OPERATION.test(o));
      if (!stepName || !operations.length || bad !== undefined) return { journeys, error: `${at}: "${bad ?? part}" is not an operation name (letters, digits and _).` };
      if (operations.length > 10) return { journeys, error: `${at}: a step takes at most 10 operations.` };
      steps.push({ name: stepName, operations });
    }
    if (steps.length > 12) return { journeys, error: `${at}: a journey has at most 12 steps.` };
    journeys.push({ key, name, steps });
  }
  if (journeys.length > 20) return { journeys, error: "At most 20 journeys." };
  return { journeys };
}

/** A percentage typed as text, as a 0–1 rate; "" is unset, NaN is wrong. */
export function rateOf(text: string): number | undefined {
  const t = text.trim();
  if (!t) return undefined;
  const n = Number(t.replace(/%$/, ""));
  return Number.isFinite(n) && n >= 0 && n <= 100 ? n / 100 : NaN;
}

export function rateText(rate: number | undefined): string {
  return rate === undefined ? "" : String(Math.round(rate * 10000) / 100);
}

export function linesOf(text: string): string[] {
  return text.split(/[\s,]+/).map((s) => s.trim()).filter(Boolean);
}

/** Whether a config sets nothing, so it can be left out. */
export function emptyConfig(c: NonNullable<ObsMobileSettings["config"]>): boolean {
  return !c.disabled && c.session_sample_rate === undefined && c.replay_sample_rate === undefined && c.mask_all_text === undefined &&
    c.batch_interval_seconds === undefined && !c.first_party_hosts?.length && !c.endpoints?.length;
}

/** A vital's band as typed: "" keeps the default. */
export type BandInputs = Record<string, { good: string; poor: string }>;

export function bandInputsOf(bands: ObsMobileSettings["vital_bands"]): BandInputs {
  const out: BandInputs = {};
  for (const [key, b] of Object.entries(bands ?? {})) out[key] = { good: b.good === undefined ? "" : String(b.good), poor: b.poor === undefined ? "" : String(b.poor) };
  return out;
}

/** The bands to save, checked as core-api checks them: a number from 0
 *  (a percentage at most 100), and good under poor once the defaults fill in
 *  what is left empty. Only vitals that have a band can take one. */
export function bandsFromInputs(defs: readonly ObsMobileVitalDef[], inputs: BandInputs): { bands?: Record<string, ObsMobileVitalBand>; error?: string } {
  const bands: Record<string, ObsMobileVitalBand> = {};
  for (const def of defs) {
    const typed = inputs[def.key];
    if (!typed || def.poor === undefined) continue;
    const band: ObsMobileVitalBand = {};
    for (const side of ["good", "poor"] as const) {
      const text = typed[side].trim();
      if (!text) continue;
      const n = Number(text);
      if (!Number.isFinite(n) || n < 0 || (def.unit === "percent" && n > 100)) return { error: `${def.label}: ${side} must be a number${def.unit === "percent" ? " from 0 to 100" : " from 0"}.` };
      band[side] = n;
    }
    const good = band.good ?? def.good;
    const poor = band.poor ?? def.poor;
    if (good !== undefined && good >= poor) return { error: `${def.label}: good must be below poor (${poor}).` };
    if (band.good !== undefined || band.poor !== undefined) bands[def.key] = band;
  }
  return Object.keys(bands).length ? { bands } : {};
}
