import type { ReactNode } from "react";
import { noteBlocks, type NoteSpan } from "../domain/noteText.ts";

const spans = (list: NoteSpan[]): ReactNode => list.map((s, i) => s.kind === "link" ? <a key={i} href={s.href} target="_blank" rel="noreferrer noopener">{s.text}</a>
  : s.kind === "strong" ? <strong key={i}>{s.text}</strong>
  : s.kind === "code" ? <code key={i}>{s.text}</code> : s.text);

/** A note as its writer meant it: headings, lists, code, bold and links. */
export function NoteText({ text }: { text: string }) {
  return <div className="obs-note-text">{noteBlocks(text).map((b, i) => {
    if (b.kind === "heading") return b.level === 3 ? <h5 key={i}>{spans(b.spans)}</h5> : <h4 key={i}>{spans(b.spans)}</h4>;
    if (b.kind === "code") return <pre key={i}><code>{b.text}</code></pre>;
    if (b.kind === "paragraph") return <p key={i}>{spans(b.spans)}</p>;
    const items = b.items.map((item, k) => <li key={k} className={item.done === undefined ? undefined : `is-task${item.done ? " is-done" : ""}`}>
      {item.done !== undefined && <input type="checkbox" checked={item.done} disabled readOnly aria-label={item.done ? "Done" : "To do"} />}<span>{spans(item.spans)}</span></li>);
    return b.ordered ? <ol key={i}>{items}</ol> : <ul key={i}>{items}</ul>;
  })}</div>;
}
