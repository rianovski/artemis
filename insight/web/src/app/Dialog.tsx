import { useEffect, useRef, type ReactNode } from "react";

/** A modal dialog: Escape and the backdrop close it, focus starts inside. */
export function Dialog({ title, onClose, children, footer, wide }: {
  title: string; onClose: () => void; children: ReactNode; footer?: ReactNode; wide?: boolean;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    const body = ref.current?.querySelector(".ai-dialog-body");
    const first = body?.querySelector<HTMLElement>("input:not([disabled]), select:not([disabled]), textarea:not([disabled])")
      ?? ref.current?.querySelector<HTMLElement>(".ai-dialog-foot button, .ai-dialog-body button");
    first?.focus();
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") close.current(); };
    document.addEventListener("keydown", onKey);
    return () => { document.removeEventListener("keydown", onKey); before?.focus?.(); };
  }, []);
  return <div className="ai-backdrop" onMouseDown={(e) => { if (e.target === e.currentTarget) onClose(); }}>
    <div className={`ai-dialog${wide ? " ai-dialog-wide" : ""}`} role="dialog" aria-modal="true" aria-label={title} ref={ref}>
      <header className="ai-dialog-head">
        <h2>{title}</h2>
        <button type="button" className="ai-icon-btn" aria-label="Close" onClick={onClose}>×</button>
      </header>
      <div className="ai-dialog-body">{children}</div>
      {footer && <footer className="ai-dialog-foot">{footer}</footer>}
    </div>
  </div>;
}
