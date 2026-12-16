import { COMPARE_CHOICES, compareLabel, readCompare, type CompareChoice, type Delta } from "../domain/observabilityCompare.ts";
import type { ObsCompareMode } from "../api/observability.ts";
import { useUrlFilter } from "./observabilityUrl.ts";

// Phase 15.3: the comparison control and the deltas it adds to the stat cards.

/** The chosen comparison, kept in the address (`f.compare`) so a link keeps it. */
export function useCompareChoice(fallback: CompareChoice): [CompareChoice, (choice: CompareChoice) => void] {
  const [filter, setFilter] = useUrlFilter<{ compare?: string }>("compare", {});
  return [readCompare(filter.compare, fallback), (choice) => setFilter({ compare: choice })];
}

export function CompareSelect({ value, onChange }: { value: CompareChoice; onChange: (choice: CompareChoice) => void }) {
  return <label className="obs-pill-select"><span>Compare</span>
    <select aria-label="Compare with an earlier period" value={value} onChange={(e) => onChange(readCompare(e.target.value, "none"))}>
      {COMPARE_CHOICES.map(([id, label]) => <option key={id} value={id}>{label}</option>)}
    </select></label>;
}

/** An arrow and a percentage under a stat's number; red only when the change is for the worse. */
export function DeltaChip({ delta, mode }: { delta: Delta | null; mode: ObsCompareMode }) {
  if (!delta) return null;
  const word = delta.tone === "worse" ? "worse" : delta.tone === "better" ? "better" : "";
  return <small className={`obs-delta is-${delta.tone}`} title={`Against the ${compareLabel(mode)}`}>
    <span aria-hidden="true">{delta.arrow}</span> {delta.text}<span className="obs-sr-only"> {delta.arrow === "▲" ? "up" : delta.arrow === "▼" ? "down" : "unchanged"}{word ? `, ${word}` : ""} against the {compareLabel(mode)}</span>
    <span className="muted" aria-hidden="true"> vs {compareLabel(mode)}</span>
  </small>;
}
