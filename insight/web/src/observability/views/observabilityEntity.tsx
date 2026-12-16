import { createContext, useContext, type ReactNode } from "react";
import { KIND_LABELS, entityLabel, type ObsEntity } from "../domain/observabilityEntity.ts";

// The one way a name on an Observability page becomes a link. ObservabilityView
// provides `open`; a panel rendered through a portal still sees it, because
// React context follows the component tree, not the DOM.

export interface ObsNav {
  open: (entity: ObsEntity) => void;
  /** Switches to another Observability view (phase 13.6's "what to check" links). */
  view?: (id: string, filter?: object) => void;
}

export const ObsNavContext = createContext<ObsNav | null>(null);

export const useObsNav = () => useContext(ObsNavContext);

/** A name that opens what it names. Outside Observability (or with nothing to open) it is plain text. */
export function EntityLink({ entity, children, code, className }: { entity: ObsEntity | null; children?: ReactNode; code?: boolean; className?: string }) {
  const nav = useObsNav();
  const text = children ?? (entity ? entityLabel(entity) : "-");
  const body = code ? <code>{text}</code> : text;
  if (!entity || !nav) return <span className={className}>{body}</span>;
  return <button type="button" className={`obs-link${className ? ` ${className}` : ""}`} data-entity={entity.kind} title={`Open ${KIND_LABELS[entity.kind].toLowerCase()} ${entityLabel(entity)}`}
    onClick={(event) => { event.stopPropagation(); nav.open(entity); }}>{body}</button>;
}

/** "Connected to": the other things this one is part of or runs on, each a link. */
export function ConnectedTo({ items }: { items: Array<{ label: string; entity: ObsEntity | null; text?: string }> }) {
  const shown = items.filter((i) => i.entity || i.text);
  if (!shown.length) return null;
  return <nav className="obs-connected-to" aria-label="Connected to">
    <span className="muted">Connected to</span>
    {shown.map((i, n) => <span key={`${i.label}-${n}`} className="obs-connected-item"><small className="muted">{i.label}</small>
      {i.entity ? <EntityLink entity={i.entity}>{i.text}</EntityLink> : <span>{i.text}</span>}</span>)}
  </nav>;
}
