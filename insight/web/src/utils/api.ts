import axios from "axios";
import { currentPath, withBase } from "../app/basePath";

/**
 * The app's one HTTP client. The session is an HttpOnly cookie; every
 * request carries X-Artemis-Request so the server accepts state changes
 * only from this app. A 401 outside sign-in sends the person to /login.
 */
const api = axios.create({
  baseURL: "/api",
  withCredentials: true,
  headers: { "X-Artemis-Request": "1" },
});

// The demo build answers every request in the page itself (src/demo).
if (import.meta.env.VITE_DEMO === "1") {
  api.defaults.adapter = async (config) => (await import("../demo/demoAdapter")).demoAdapter(config);
}

api.interceptors.response.use(
  (response) => response,
  (error) => {
    const status = error?.response?.status;
    const url: string = error?.config?.url ?? "";
    if (status === 401 && !url.startsWith("/auth/") && currentPath() !== "/login") {
      const back = `${currentPath()}${window.location.search}`;
      window.location.assign(withBase(`/login?return=${encodeURIComponent(back)}`));
    }
    return Promise.reject(error);
  },
);

/** The server's error message, or a fallback. */
export function errorMessage(reason: unknown, fallback = "Something went wrong"): string {
  const data = (reason as { response?: { data?: { error?: unknown } } })?.response?.data;
  return typeof data?.error === "string" ? data.error : fallback;
}

export default api;
