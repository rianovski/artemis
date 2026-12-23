import { useEffect, useState } from "react";
import { FILL_MIN, rowsToFill } from "../domain/fillRows.ts";

/** What sits under an element inside its parent, gaps included. */
function heightAfter(el: Element): number {
  let sum = 0;
  for (let next = el.nextElementSibling; next; next = next.nextElementSibling) sum += (next as HTMLElement).offsetHeight + 12;
  return sum;
}

/**
 * The page size that brings a list down to the end of the facets beside it:
 * put `ref` on the list's card and page by `size`. Facets that are folded, or
 * shorter than the window, leave the window's end as the mark. Measured again when
 * the facets or the window change size and when `rows` does, never when the
 * card itself grows, so it cannot chase its own height.
 */
export function useFillRows(rows: number): { ref: (card: HTMLElement | null) => void; size: number } {
  const [card, setCard] = useState<HTMLElement | null>(null);
  const [size, setSize] = useState(FILL_MIN);
  useEffect(() => {
    const side = card?.closest(".obs-explorer")?.querySelector<HTMLElement>(".obs-explorer-side");
    if (!card || !side) return;
    const measure = () => {
      const row = card.querySelector("tbody tr"), wrap = card.querySelector(".table-wrap");
      // On a phone the facets are above the list, not beside it.
      if (!row || !wrap || !window.matchMedia("(min-width: 900px)").matches) { setSize(FILL_MIN); return; }
      const scroller = card.closest("main");
      const pad = scroller ? parseFloat(getComputedStyle(scroller).paddingBottom) || 0 : 0;
      const windowEnd = scroller ? scroller.getBoundingClientRect().top - scroller.scrollTop + scroller.clientHeight - pad : window.innerHeight;
      const box = row.getBoundingClientRect();
      setSize(rowsToFill(box.top, Math.max(side.getBoundingClientRect().bottom, windowEnd), heightAfter(wrap) + heightAfter(card), box.height));
    };
    measure();
    const watch = new ResizeObserver(measure);
    watch.observe(side);
    window.addEventListener("resize", measure);
    return () => { watch.disconnect(); window.removeEventListener("resize", measure); };
  }, [card, rows]);
  return { ref: setCard, size };
}
