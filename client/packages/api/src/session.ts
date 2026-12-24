// A session that holds both tokens and refreshes them itself: the web app's, and the
// desktop's in Electron's main process (the renderer only ever asks main for a token).
//
// A refresh token works once. Sending a spent one again more than 30 s later signs that
// sign-in out everywhere (cloud/api/frontend.md, Tokens), so refreshes never overlap:
// callers in this process share one, and `lock` serialises them across tabs or windows.

import type { Session } from "./http";

export interface Tokens {
  readonly access: string;
  readonly refresh: string;
}

/** What a sign-in hands back: the website gets no refresh token, which stays in its cookie. */
export interface SignInTokens {
  readonly access: string;
  readonly refresh?: string;
}

/** Where the tokens live between calls. */
export interface TokenStore {
  load(): Promise<Tokens | null>;
  save(tokens: Tokens | null): Promise<void>;
}

/** Runs `task` while no other tab or window runs one under the same lock. */
export type Lock = <T>(task: () => Promise<T>) => Promise<T>;

export interface RefreshingSessionOptions {
  readonly store: TokenStore;
  /** Trade a refresh token for new tokens: null when the server refused it (a 401). Throws when it can't be reached. */
  readonly refresh: (refreshToken: string) => Promise<Tokens | null>;
  readonly lock?: Lock;
  /** The session ended: a refresh was refused. */
  readonly onSignedOut?: () => void;
}

export interface RefreshingSession extends Session {
  signIn(tokens: Tokens): Promise<void>;
  signOut(): Promise<void>;
}

/** Tokens in this process's memory only: gone on reload. */
export function memoryStore(): TokenStore {
  let held: Tokens | null = null;
  return {
    load: () => Promise.resolve(held),
    save: (tokens) => {
      held = tokens;
      return Promise.resolve();
    },
  };
}

/** The Web Locks API where there is one; otherwise this process's own queue suffices. */
export function webLock(name = "tidani-refresh"): Lock {
  return <T>(task: () => Promise<T>): Promise<T> => {
    const locks = (globalThis.navigator as Navigator | undefined)?.locks;
    if (locks === undefined) return task();
    return locks.request(name, task);
  };
}

export function refreshingSession(options: RefreshingSessionOptions): RefreshingSession {
  const lock: Lock = options.lock ?? ((task) => task());
  let inFlight: Promise<string | null> | null = null;

  const renewNow = (stale: string) => lock(async () => {
    const held = await options.store.load();
    if (held === null) return null;
    // Someone else refreshed while this waited for the lock: use theirs.
    if (held.access !== stale) return held.access;
    const fresh = await options.refresh(held.refresh);
    await options.store.save(fresh);
    if (fresh === null) options.onSignedOut?.();
    return fresh?.access ?? null;
  });

  return {
    async access() {
      return (await options.store.load())?.access ?? null;
    },
    renew(stale) {
      inFlight ??= renewNow(stale).finally(() => {
        inFlight = null;
      });
      return inFlight;
    },
    signIn: (tokens) => options.store.save(tokens),
    signOut: () => options.store.save(null),
  };
}

export interface CookieSessionOptions {
  /** A fresh access token from the cookie: null when it was refused (a 401). Throws when the cloud can't be reached. */
  readonly refresh: () => Promise<string | null>;
  readonly lock?: Lock;
  readonly onSignedOut?: () => void;
}

export interface CookieSession extends Session {
  /** Pick up the session the cookie holds, if any: on load, so a reload stays signed in. */
  restore(): Promise<boolean>;
  signIn(tokens: SignInTokens): Promise<void>;
  /** Forget the access token here; the cloud clears the cookie when signing out. */
  signOut(): Promise<void>;
}

/**
 * The website's session: the access token in this tab's memory, the refresh token in the
 * cloud's HttpOnly cookie, out of the page's reach. The browser always sends the newest
 * cookie, so refreshes in different tabs only must not overlap: `lock` (a Web Lock) sees to it.
 */
export function cookieSession(options: CookieSessionOptions): CookieSession {
  const lock: Lock = options.lock ?? ((task) => task());
  let access: string | null = null;
  let inFlight: Promise<string | null> | null = null;

  const renew = (): Promise<string | null> => {
    inFlight ??= lock(async () => {
      const held = access;
      const fresh = await options.refresh();
      access = fresh;
      if (fresh === null && held !== null) options.onSignedOut?.();
      return fresh;
    }).finally(() => {
      inFlight = null;
    });
    return inFlight;
  };

  return {
    access: () => Promise.resolve(access),
    renew: () => renew(),
    restore: async () => (await renew()) !== null,
    signIn: (tokens) => {
      access = tokens.access;
      return Promise.resolve();
    },
    signOut: () => {
      access = null;
      return Promise.resolve();
    },
  };
}
