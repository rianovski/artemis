import { StrictMode, useEffect } from "react";
import { createRoot } from "react-dom/client";
import "@fontsource-variable/plus-jakarta-sans";
import "./app/app.css";
import { Login } from "./app/Login";
import { navigate, usePath } from "./app/router";
import { SessionProvider, useSession } from "./app/session";
import { Shell } from "./app/Shell";
import { ToastProvider } from "./app/toast";

function App() {
  const { user, loading, refresh } = useSession();
  const path = usePath();
  useEffect(() => {
    if (loading) return;
    if (!user && path !== "/login") {
      const back = path === "/" ? "" : `?return=${encodeURIComponent(path + window.location.search)}`;
      navigate(`/login${back}`, true);
    } else if (user && (path === "/login" || path === "/")) {
      navigate("/observability", true);
    }
  }, [user, loading, path]);
  if (loading) return <div className="ai-splash" aria-busy="true" />;
  if (!user) return path === "/login" ? <Login onSignedIn={refresh} /> : null;
  return <Shell />;
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <SessionProvider>
      <ToastProvider>
        <App />
      </ToastProvider>
    </SessionProvider>
  </StrictMode>,
);
