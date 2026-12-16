export const SESSION_STORAGE_KEYS = {
  token: "console_token",
  user: "console_user",
  // Set by an explicit Sign Out and cleared by the next sign-in: the next SSO
  // attempt then asks Microsoft for its account picker, so signing out is
  // how a user switches accounts while every other SSO sign-in stays silent.
  ssoSelectAccount: "console_sso_select_account",
} as const;

export const GUEST_TOKEN = "guest_mode" as const;

export type SessionUser = {
  name?: string;
  role?: string;
  initial?: string;
  [key: string]: unknown;
};

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export interface SessionStore {
  readToken(): string | null;
  readUser(): SessionUser | null;
  isGuest(): boolean;
  setGuest(): SessionUser;
  setAuthenticated(token: string, user: SessionUser): void;
  clear(): void;
  markSignedOut(): void;
  wantsAccountChoice(): boolean;
}

const defaultStorage = (): StorageLike => {
  if (typeof window === "undefined") {
    throw new Error("A storage adapter is required outside a browser");
  }
  return window.localStorage;
};

/**
 * Storage boundary preserving the legacy localStorage keys and guest payload.
 * It intentionally does not persist anything beyond console_token/user and
 * the sign-out marker that makes the next SSO sign-in offer an account choice.
 */
export function createSessionStore(storage: StorageLike = defaultStorage()): SessionStore {
  return {
    readToken: () => storage.getItem(SESSION_STORAGE_KEYS.token),
    readUser: () => {
      const raw = storage.getItem(SESSION_STORAGE_KEYS.user);
      if (!raw) return null;
      try {
        return JSON.parse(raw) as SessionUser;
      } catch {
        return null;
      }
    },
    isGuest: () => storage.getItem(SESSION_STORAGE_KEYS.token) === GUEST_TOKEN,
    setGuest: () => {
      // This pseudo-session never calls the backend, so it never receives a
      // real menu_permissions matrix. Without an explicit one here,
      // computeRoleVisibility's fail-open default (no permissions data =
      // visible) leaks every gated menu, including opt-in ones like
      // Smart Contract/Performance Analytics, to anyone who clicks
      // "Continue as Guest" with no credentials at all. teams is denied here
      // as deliberate policy: an anonymous visitor gets the standby calendar
      // and the Team Members button on it, not the Teams management screen.
      // A signed-in guest is governed by role_menu_permissions instead, so
      // the two only agree once an administrator turns Teams off for the
      // guest role on the Menu Permissions page.
      const user: SessionUser = {
        name: "Guest User",
        role: "guest",
        initial: "GU",
        menu_permissions: { "smart-contract": false, "performance-analytics": false, teams: false },
      };
      storage.setItem(SESSION_STORAGE_KEYS.token, GUEST_TOKEN);
      storage.setItem(SESSION_STORAGE_KEYS.user, JSON.stringify(user));
      return user;
    },
    setAuthenticated: (token, user) => {
      storage.setItem(SESSION_STORAGE_KEYS.token, token);
      storage.setItem(SESSION_STORAGE_KEYS.user, JSON.stringify(user));
      storage.removeItem(SESSION_STORAGE_KEYS.ssoSelectAccount);
    },
    clear: () => {
      storage.removeItem(SESSION_STORAGE_KEYS.token);
      storage.removeItem(SESSION_STORAGE_KEYS.user);
    },
    markSignedOut: () => storage.setItem(SESSION_STORAGE_KEYS.ssoSelectAccount, "1"),
    wantsAccountChoice: () => storage.getItem(SESSION_STORAGE_KEYS.ssoSelectAccount) === "1",
  };
}
