import { useLoadPiece } from "./LoadProgress.tsx";

/**
 * Shimmering placeholder lines shown while a section loads, with how far it
 * has come. Each one counts as a section of the page's loading bar until its
 * data replaces it.
 */
export function Skeleton({ lines = 3, label = "Loading" }: { lines?: number; label?: string }) {
  const percent = useLoadPiece(label, lines);
  return <div className="skeleton-block" role="status" aria-label={`${label} ${percent}%`}>
    <div className="skeleton-progress" aria-hidden="true">
      <span className="skeleton-progress-label">{label}…</span>
      <span className="skeleton-progress-track"><span style={{ width: `${percent}%` }} /></span>
      <span className="skeleton-progress-pct">{percent}%</span>
    </div>
    {Array.from({ length: lines }, (_, index) => <span key={index} className="skeleton-line" style={{ width: `${[92, 78, 64, 86, 70][index % 5]}%` }} />)}
  </div>;
}
