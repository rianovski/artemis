import { useEffect, useRef, type ReactNode } from "react";
import { createPortal } from "react-dom";

export interface DialogProps {
  id?: string;
  label: string;
  className?: string;
  onClose: () => void;
  children: ReactNode;
  dismissOnBackdrop?: boolean;
}

const openDialogs: HTMLElement[] = [];
let previousOverflow = "";
let pendingFocusReturn: HTMLElement | null = null;
const focusable = 'button:not([disabled]), a[href], input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), [tabindex="0"]';

/** Shared visual/focus boundary; callers retain their own save and cancellation rules. */
export function Dialog({ id, label, className = "", onClose, children, dismissOnBackdrop = false }: DialogProps) {
  const card = useRef<HTMLDivElement>(null);
  const returnTarget = useRef<HTMLElement | null>(null);
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    const element = card.current;
    if (!element) return;
    const active = document.activeElement as HTMLElement | null;
    // Retain the original trigger through StrictMode's setup/cleanup probe.
    // A sheet replaced by another dialog hands its return target to that dialog.
    const trigger = returnTarget.current ?? (active === document.body ? pendingFocusReturn : active);
    returnTarget.current = trigger;
    if (!openDialogs.length) {
      previousOverflow = document.body.style.overflow;
      document.body.style.overflow = "hidden";
    }
    openDialogs.push(element);
    const candidates = () => Array.from(element.querySelectorAll<HTMLElement>(focusable)).filter(node => node.getClientRects().length > 0 && !node.closest('[hidden], [inert]'));
    // The first field, not the header's Close button: a dialog opened to type a name starts in the name.
    const all = candidates();
    (element.querySelector<HTMLElement>('[autofocus]') ?? all.find((node) => node.matches('input:not([type=hidden]), select, textarea')) ?? all[0] ?? element).focus();
    const onKey = (event: KeyboardEvent) => {
      if (openDialogs.at(-1) !== element) return;
      if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); close.current(); }
      if (event.key !== "Tab") return;
      const items = candidates();
      const first = items[0];
      const last = items.at(-1);
      if (!first) { event.preventDefault(); element.focus(); return; }
      if (event.shiftKey && (document.activeElement === first || !items.includes(document.activeElement as HTMLElement))) { event.preventDefault(); last?.focus(); }
      else if (!event.shiftKey && (document.activeElement === last || !items.includes(document.activeElement as HTMLElement))) { event.preventDefault(); first.focus(); }
    };
    const containFocus = (event: FocusEvent) => {
      if (openDialogs.at(-1) === element && !element.contains(event.target as Node)) (candidates()[0] ?? element).focus();
    };
    document.addEventListener("keydown", onKey, true);
    document.addEventListener("focusin", containFocus);
    return () => {
      document.removeEventListener("keydown", onKey, true);
      document.removeEventListener("focusin", containFocus);
      const index = openDialogs.indexOf(element);
      if (index >= 0) openDialogs.splice(index, 1);
      if (!openDialogs.length) document.body.style.overflow = previousOverflow;
      pendingFocusReturn = trigger;
      queueMicrotask(() => {
        if (openDialogs.length) return;
        if (trigger?.isConnected && trigger.getClientRects().length) trigger.focus();
        else document.getElementById("main-content")?.focus();
        pendingFocusReturn = null;
      });
    };
  }, []);
  const dialog = <div id={id} className="modal-backdrop show" onMouseDown={event => {
    if (dismissOnBackdrop && event.target === event.currentTarget) onClose();
  }}>
    <div ref={card} className={`modal-card ${className}`} role="dialog" aria-modal="true" aria-label={label} tabIndex={-1}>{children}</div>
  </div>;
  return typeof document === "undefined" ? dialog : createPortal(<div className="obs-root">{dialog}</div>, document.body);
}
