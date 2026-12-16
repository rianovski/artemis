import { createContext, useCallback, useContext, useMemo, useRef, useState, type ReactNode } from "react";

type Tone = "info" | "error" | "success";
interface Toast { id: number; tone: Tone; message: string }

const ToastContext = createContext<(message: string, tone?: Tone) => void>(() => {});

export function ToastProvider({ children }: { children: ReactNode }) {
  const [toasts, setToasts] = useState<Toast[]>([]);
  const next = useRef(1);
  const show = useCallback((message: string, tone: Tone = "info") => {
    const id = next.current++;
    setToasts((all) => [...all.slice(-3), { id, tone, message }]);
    window.setTimeout(() => setToasts((all) => all.filter((t) => t.id !== id)), tone === "error" ? 7000 : 4000);
  }, []);
  const value = useMemo(() => show, [show]);
  return <ToastContext.Provider value={value}>
    {children}
    <div className="ai-toasts" role="status" aria-live="polite">
      {toasts.map((t) => <div key={t.id} className={`ai-toast ai-toast-${t.tone}`}
        onClick={() => setToasts((all) => all.filter((x) => x.id !== t.id))}>{t.message}</div>)}
    </div>
  </ToastContext.Provider>;
}

export const useToast = () => useContext(ToastContext);
