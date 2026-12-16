import { peerKind } from "../domain/observabilityPeers.ts";

/** A small mark per kind of peer, drawn in the kind's token colour: a database is a cylinder, the internet a globe. */
export function PeerGlyph({ kind, size = 14 }: { kind: string; size?: number }) {
  const color = peerKind(kind).color;
  const common = { fill: "none", stroke: color, strokeWidth: 1.6, strokeLinecap: "round" as const, strokeLinejoin: "round" as const };
  let shape;
  switch (kind) {
    case "database": shape = <><ellipse cx="8" cy="4" rx="5" ry="2" {...common} /><path d="M3 4v8c0 1.1 2.2 2 5 2s5-.9 5-2V4M3 8c0 1.1 2.2 2 5 2s5-.9 5-2" {...common} /></>; break;
    case "cache": shape = <path d="M9 1.5 3.5 9H8l-1 5.5L12.5 7H8z" {...common} />; break;
    case "queue": shape = <path d="M2 4h9M2 8h12M2 12h9M12 2.5 14 4l-2 1.5" {...common} />; break;
    case "external": shape = <><circle cx="8" cy="8" r="6" {...common} /><path d="M2 8h12M8 2c2 2 2 10 0 12M8 2c-2 2-2 10 0 12" {...common} /></>; break;
    case "private": shape = <><rect x="2.5" y="3" width="11" height="10" rx="2" {...common} strokeDasharray="2.5 2" /><circle cx="8" cy="8" r="1.5" {...common} /></>; break;
    case "kubernetes": shape = <path d="M8 1.5 13.8 4.8v6.4L8 14.5 2.2 11.2V4.8z" {...common} />; break;
    case "local": shape = <path d="M12 5a5 5 0 1 0 .8 4M12 2v3H9" {...common} />; break;
    default: shape = <rect x="2.5" y="2.5" width="11" height="11" rx="3" {...common} />;
  }
  return <svg className="obs-peer-glyph" viewBox="0 0 16 16" width={size} height={size} aria-hidden="true" focusable="false">{shape}</svg>;
}
