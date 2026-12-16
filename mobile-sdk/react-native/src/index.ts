import { useEffect } from 'react';
import { NativeModules } from 'react-native';

/**
 * Artemis Mobile for React Native.
 *
 * The native SDK starts itself (Info.plist on iOS, the Gradle plugin on Android) and
 * records sessions, taps, network calls, crashes and the replay with no JavaScript.
 * This package adds what only JavaScript knows: which screen is showing, and
 * JavaScript errors with their JavaScript stack. Importing it installs the error handler.
 */

type Attributes = Record<string, string | number | boolean | null | undefined>;

interface Native {
  startView(name: string): void;
  stopView(): void;
  reportFullyDrawn(): void;
  setUser(id: string | null, name: string | null, email: string | null, attributes: Record<string, string | null>): void;
  clearUser(): void;
  setAttribute(key: string, value: string | null): void;
  setFeatureFlag(name: string, value: string | null): void;
  clearFeatureFlags(): void;
  setTrackingConsent(granted: boolean): void;
  addError(type: string, message: string, stack: string, attributes: Attributes): void;
  /** Synchronous: the error is on disk when it returns (the app ends right after). */
  addFatalError(type: string, message: string, stack: string, attributes: Attributes): null;
  event(name: string, attributes: Attributes): void;
  flush(): void;
  sessionId(): Promise<string>;
}

const native: Native | undefined = NativeModules.ArtemisMobileReactNative;
let warned = false;

/** Calls the native module; an app without it (Expo Go, a test) keeps working. */
function call<K extends keyof Native>(name: K, ...args: Parameters<Native[K]>): ReturnType<Native[K]> | undefined {
  if (!native) {
    if (__DEV__ && !warned) {
      warned = true;
      console.warn('artemis-mobile-react-native: the native module is not linked (run pod install / rebuild the app).');
    }
    return undefined;
  }
  try {
    return (native[name] as (...a: unknown[]) => ReturnType<Native[K]>)(...args);
  } catch {
    return undefined;
  }
}

function strings(attributes?: Record<string, string | null | undefined>): Record<string, string | null> {
  const out: Record<string, string | null> = {};
  for (const [k, v] of Object.entries(attributes ?? {})) out[k] = v ?? null;
  return out;
}

function errorParts(error: unknown): { type: string; message: string; stack: string } {
  if (error instanceof Error) {
    return { type: error.name || 'Error', message: error.message, stack: error.stack ?? '' };
  }
  if (error && typeof error === 'object' && 'message' in error) {
    const e = error as { name?: unknown; message?: unknown; stack?: unknown };
    return { type: String(e.name ?? 'Error'), message: String(e.message), stack: String(e.stack ?? '') };
  }
  return { type: typeof error, message: String(error), stack: '' };
}

export const Artemis = {
  /** The screen now showing; the newest one wins. Call it from the navigator (see trackNavigation). */
  startView(name: string): void {
    call('startView', name);
  },
  /** The screen is gone and no other has taken its place yet. */
  stopView(): void {
    call('stopView');
  },
  /** The current screen has its content (not just its skeleton): its load time ends here. */
  reportFullyDrawn(): void {
    call('reportFullyDrawn');
  },
  /** After login: who the session belongs to. `attributes` as setAttribute. */
  setUser(user: { id?: string | null; name?: string | null; email?: string | null; attributes?: Record<string, string | null | undefined> }): void {
    call('setUser', user.id ?? null, user.name ?? null, user.email ?? null, strings(user.attributes));
  },
  /** On logout. */
  clearUser(): void {
    call('clearUser');
  },
  /** A value of the app's own on every later event (codes, not personal data); null removes it. */
  setAttribute(key: string, value: string | null): void {
    call('setAttribute', key, value);
  },
  /** A feature flag or experiment the run is under; null removes it. */
  setFeatureFlag(name: string, value: string | null): void {
    call('setFeatureFlag', name, value);
  },
  clearFeatureFlags(): void {
    call('clearFeatureFlags');
  },
  /** For apps that ask first (ArtemisTrackingConsent = NO / trackingConsent = false). */
  setTrackingConsent(granted: boolean): void {
    call('setTrackingConsent', granted);
  },
  /** A handled error worth seeing, with its JavaScript stack. */
  addError(error: unknown, attributes: Attributes = {}): void {
    const { type, message, stack } = errorParts(error);
    call('addError', type, message, stack, { 'error.source': 'javascript', ...attributes });
  },
  /**
   * An event of the app's own (`checkout.submit`). Give it `outcome` (`success`,
   * `failure`, `cancelled`), `error.type` and `duration_ms`.
   */
  event(name: string, attributes: Attributes = {}): void {
    call('event', name, attributes);
  },
  /** Writes what is waiting to disk and starts sending it. */
  flush(): void {
    call('flush');
  },
  /** The current session id (to link a support ticket to its replay); '' when not started. */
  async sessionId(): Promise<string> {
    return (await call('sessionId')) ?? '';
  },
};

/** What trackNavigation needs from a React Navigation container ref (`createNavigationContainerRef()`). */
export interface NavigationRefLike {
  getCurrentRoute(): { name: string } | undefined;
  addListener(event: 'state', listener: () => void): () => void;
}

/**
 * Names each screen after its React Navigation route. Call it from the container's
 * `onReady`; it returns a function that stops it.
 *
 *     const navigationRef = createNavigationContainerRef();
 *     <NavigationContainer ref={navigationRef} onReady={() => trackNavigation(navigationRef)}>
 */
export function trackNavigation(ref: NavigationRefLike, nameOf: (route: { name: string }) => string = (r) => r.name): () => void {
  let last: string | undefined;
  const update = () => {
    const route = ref.getCurrentRoute();
    if (!route) return;
    const name = nameOf(route);
    if (name && name !== last) {
      last = name;
      Artemis.startView(name);
    }
  };
  update();
  return ref.addListener('state', update);
}

/** For apps without React Navigation: names the screen while the component is shown. */
export function useArtemisScreen(name: string): void {
  useEffect(() => {
    Artemis.startView(name);
  }, [name]);
}

/**
 * Every uncaught JavaScript error, then React Native's own handler. A fatal one is written
 * to disk first and sent on the next launch: the native crash that follows has no
 * JavaScript stack.
 */
function installErrorHandler(): void {
  const g = globalThis as unknown as {
    ErrorUtils?: {
      getGlobalHandler(): ((error: unknown, isFatal?: boolean) => void) | undefined;
      setGlobalHandler(handler: (error: unknown, isFatal?: boolean) => void): void;
    };
    __artemisErrorHandler?: boolean;
  };
  if (!g.ErrorUtils || g.__artemisErrorHandler) return;
  g.__artemisErrorHandler = true;
  const previous = g.ErrorUtils.getGlobalHandler();
  g.ErrorUtils.setGlobalHandler((error, isFatal) => {
    try {
      const { type, message, stack } = errorParts(error);
      const attributes = { 'error.source': 'javascript', 'error.handled': false, 'error.fatal': Boolean(isFatal) };
      // Asynchronous calls may not reach the native side before a fatal error ends the
      // app, so a fatal one goes through a synchronous call that writes it to disk.
      if (isFatal) call('addFatalError', type, message, stack, attributes);
      else call('addError', type, message, stack, attributes);
    } catch {
      // never stand between the app and its own handler
    }
    previous?.(error, isFatal);
  });
}

installErrorHandler();

export default Artemis;
