// The small part of Markdown people write in notes: headings, lists, code,
// bold and links. It is read into plain data and drawn as React elements, so
// a note can never carry HTML into the page.

export type NoteSpan = { kind: "text" | "strong" | "code"; text: string } | { kind: "link"; text: string; href: string };
export type NoteBlock =
  | { kind: "heading"; level: 1 | 2 | 3; spans: NoteSpan[] }
  | { kind: "paragraph"; spans: NoteSpan[] }
  | { kind: "list"; ordered: boolean; items: { spans: NoteSpan[]; done?: boolean }[] }
  | { kind: "code"; text: string };

const SPAN = /`([^`\n]+)`|\*\*([^*\n]+)\*\*|\[([^\]\n]+)\]\((https?:\/\/[^\s)]+)\)|(https?:\/\/[^\s<>)\]]+[^\s<>)\].,;:!?])/g;

/** Splits a line of a note into plain text, bold, code and links (http and https only). */
export function noteSpans(line: string): NoteSpan[] {
  const out: NoteSpan[] = [];
  let at = 0;
  for (const m of line.matchAll(SPAN)) {
    if (m.index > at) out.push({ kind: "text", text: line.slice(at, m.index) });
    if (m[1] !== undefined) out.push({ kind: "code", text: m[1] });
    else if (m[2] !== undefined) out.push({ kind: "strong", text: m[2] });
    else if (m[3] !== undefined) out.push({ kind: "link", text: m[3], href: m[4] });
    else out.push({ kind: "link", text: m[5], href: m[5] });
    at = m.index + m[0].length;
  }
  if (at < line.length) out.push({ kind: "text", text: line.slice(at) });
  return out;
}

/** Reads a note into blocks. Anything it does not know stays the text it was. */
export function noteBlocks(text: string): NoteBlock[] {
  const out: NoteBlock[] = [];
  let para: string[] = [];
  let code: string[] | null = null;
  const flush = () => {
    if (para.length) out.push({ kind: "paragraph", spans: noteSpans(para.join("\n")) });
    para = [];
  };
  for (const line of text.replace(/\r\n?/g, "\n").split("\n")) {
    if (/^\s*```/.test(line)) {
      if (code) { out.push({ kind: "code", text: code.join("\n") }); code = null; } else { flush(); code = []; }
      continue;
    }
    if (code) { code.push(line); continue; }
    if (!line.trim()) { flush(); continue; }
    const heading = /^(#{1,6})\s+(.+?)\s*#*$/.exec(line);
    if (heading) {
      flush();
      out.push({ kind: "heading", level: Math.min(heading[1].length, 3) as 1 | 2 | 3, spans: noteSpans(heading[2]) });
      continue;
    }
    const item = /^\s*(?:([-*•])|\d{1,3}[.)])\s+(.*)$/.exec(line);
    if (item) {
      flush();
      const ordered = !item[1];
      const box = /^\[([ xX])\]\s+(.*)$/.exec(item[2]);
      const entry = { spans: noteSpans(box ? box[2] : item[2]), ...(box ? { done: box[1] !== " " } : {}) };
      const last = out[out.length - 1];
      if (last?.kind === "list" && last.ordered === ordered) last.items.push(entry);
      else out.push({ kind: "list", ordered, items: [entry] });
      continue;
    }
    para.push(line);
  }
  if (code) out.push({ kind: "code", text: code.join("\n") });
  flush();
  return out;
}

const plain = (spans: NoteSpan[]) => spans.map((s) => s.text).join("");

/** The first words of a note that say something: its headings are left out unless there is nothing else. */
export function noteExcerpt(text: string, max = 160): string {
  const blocks = noteBlocks(text);
  const body = blocks.flatMap((b) => b.kind === "paragraph" ? [plain(b.spans)] : b.kind === "list" ? b.items.map((i) => plain(i.spans)) : []);
  const words = (body.length ? body : blocks.flatMap((b) => b.kind === "heading" ? [plain(b.spans)] : [])).join(" ").replace(/\s+/g, " ").trim();
  if (words.length <= max) return words;
  const cut = words.slice(0, max);
  return `${cut.slice(0, Math.max(cut.lastIndexOf(" "), max / 2)).trimEnd()}…`;
}

/** What a block is called in a notebook's contents: a note by its first heading or words. */
export function noteTitle(text: string): string {
  const heading = noteBlocks(text).find((b) => b.kind === "heading");
  return heading?.kind === "heading" ? plain(heading.spans) : noteExcerpt(text, 48);
}
