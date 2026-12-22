import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from "react";
import api from "../utils/api";
import { withBase } from "./basePath";

export type Role = "admin" | "operator" | "viewer";

export interface User {
  id: number;
  username: string;
  full_name: string;
  email: string;
  role: Role;
  active: boolean;
  siem: boolean;
  sso: boolean;
  has_password: boolean;
  teams: string[];
}

export interface AuthConfig {
  password_login: boolean;
  sso: { enabled: boolean; name: string };
}

interface Session {
  user: User | null;
  loading: boolean;
  refresh: () => Promise<void>;
  signOut: () => Promise<void>;
}

const SessionContext = createContext<Session>({ user: null, loading: true, refresh: async () => {}, signOut: async () => {} });

export function SessionProvider({ children }: { children: ReactNode }) {
  const [user, setUser] = useState<User | null>(null);
  const [loading, setLoading] = useState(true);
  const refresh = useCallback(async () => {
    try {
      const { data } = await api.get("/auth/me");
      setUser(data.user);
    } catch {
      setUser(null);
    } finally {
      setLoading(false);
    }
  }, []);
  const signOut = useCallback(async () => {
    try { await api.post("/auth/logout"); } catch { /* the cookie is gone either way */ }
    setUser(null);
    window.location.assign(withBase("/login"));
  }, []);
  useEffect(() => { void refresh(); }, [refresh]);
  const value = useMemo(() => ({ user, loading, refresh, signOut }), [user, loading, refresh, signOut]);
  return <SessionContext.Provider value={value}>{children}</SessionContext.Provider>;
}

export const useSession = () => useContext(SessionContext);

export const displayName = (u: Pick<User, "full_name" | "username">) => u.full_name || u.username;
