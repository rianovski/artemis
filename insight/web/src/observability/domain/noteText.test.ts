import assert from "node:assert/strict";
import { test } from "node:test";
import { noteBlocks, noteExcerpt, noteSpans, noteTitle } from "./noteText.ts";

test("a note is read into headings, paragraphs, lists and code", () => {
  const blocks = noteBlocks("## What happened\nCharges failed\nwith 504.\n\n- Roll back\n- [x] Add a monitor\n\n1. first\n2) second\n```\n# not a heading\n```");
  assert.deepEqual(blocks.map((b) => b.kind), ["heading", "paragraph", "list", "list", "code"]);
  assert.deepEqual(blocks[1], { kind: "paragraph", spans: [{ kind: "text", text: "Charges failed\nwith 504." }] });
  assert.deepEqual(blocks[2].kind === "list" && blocks[2].items.map((i) => i.done), [undefined, true]);
  assert.equal(blocks[3].kind === "list" && blocks[3].ordered, true);
  assert.deepEqual(blocks[4], { kind: "code", text: "# not a heading" });
});

test("a fence that is never closed keeps its text", () => {
  assert.deepEqual(noteBlocks("```\nselect 1"), [{ kind: "code", text: "select 1" }]);
});

test("only http and https links become links", () => {
  assert.deepEqual(noteSpans("see [run](https://ci.example/1), **now** in `orders`"), [
    { kind: "text", text: "see " }, { kind: "link", text: "run", href: "https://ci.example/1" }, { kind: "text", text: ", " },
    { kind: "strong", text: "now" }, { kind: "text", text: " in " }, { kind: "code", text: "orders" },
  ]);
  assert.deepEqual(noteSpans("[x](javascript:alert(1))"), [{ kind: "text", text: "[x](javascript:alert(1))" }]);
  assert.deepEqual(noteSpans("at https://ci.example/2."), [{ kind: "text", text: "at " }, { kind: "link", text: "https://ci.example/2", href: "https://ci.example/2" }, { kind: "text", text: "." }]);
});

test("text that only looks like Markdown stays as written", () => {
  assert.deepEqual(noteBlocks("#4711 is open\n5 * 3 ** 2"), [{ kind: "paragraph", spans: [{ kind: "text", text: "#4711 is open\n5 * 3 ** 2" }] }]);
});

test("an excerpt skips headings and is cut between words", () => {
  assert.equal(noteExcerpt("## What happened\nCharges **failed** with 504."), "Charges failed with 504.");
  assert.equal(noteExcerpt("## Only a heading"), "Only a heading");
  assert.equal(noteExcerpt("one two three four five", 14), "one two three…");
  assert.equal(noteTitle("Intro\n\n## Next steps"), "Next steps");
  assert.equal(noteTitle(""), "");
});
