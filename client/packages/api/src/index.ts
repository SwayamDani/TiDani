// @tidani/api: every call the web and desktop apps make to the cloud. Nothing else in
// client/ touches the network (the lint config refuses fetch and WebSocket outside here).

import { historyApi, voiceApi } from "./ask";
import { authApi } from "./auth";
import { computersApi } from "./computers";
import { Http, type HttpOptions, type Session } from "./http";
import { knowledgeApi } from "./knowledge";
import { watchLog, type LogHandlers } from "./log-socket";
import { peopleApi, teamsApi } from "./people";
import { QuestionSocket, type QuestionHandlers, type SocketLike } from "./question-socket";
import { cookieSession, refreshingSession, type CookieSession, type Lock, type RefreshingSession, type TokenStore } from "./session";
import { ApiError } from "./errors";
import { billingApi, driveApi, workspaceApi } from "./workspace";

export * from "./ask";
export * from "./auth";
export * from "./clearance";
export * from "./computers";
export * from "./errors";
export { Http, seg, type Call, type HttpOptions, type Query, type Session } from "./http";
export * from "./knowledge";
export * from "./log-socket";
export * from "./people";
export * from "./question-socket";
export * from "./session";
export * from "./workspace";

export interface ApiOptions extends HttpOptions {
  /** Opens sockets; the browser's WebSocket by default. */
  readonly openSocket?: (url: string, protocols: string[]) => SocketLike;
}

/** The calls, by area, over one HTTP client and session. */
export function createApi(options: ApiOptions, session: Session) {
  const http = new Http(options);
  http.useSession(session);
  const token = async (fresh: boolean) => {
    const held = await session.access();
    if (!fresh || held === null) return held;
    return session.renew(held);
  };
  const socket = options.openSocket === undefined ? {} : { open: options.openSocket };
  const computers = computersApi(http);
  return {
    http,
    auth: authApi(http),
    history: historyApi(http),
    voice: voiceApi(http),
    computers,
    servers: { createEnrollKey: computers.createServerKey },
    knowledge: knowledgeApi(http),
    people: peopleApi(http),
    teams: teamsApi(http),
    workspace: workspaceApi(http),
    billing: billingApi(http),
    drive: driveApi(http),
    /** A socket for one question. Call `ask` on it; `cancel` stops the answer. */
    question: (handlers: QuestionHandlers) => new QuestionSocket({ baseUrl: http.baseUrl, token, ...socket }, handlers),
    watchLog: (computer: string, handlers: LogHandlers) =>
      watchLog(computer, { baseUrl: http.baseUrl, token: () => session.access(), ...socket }, handlers),
  };
}

export type Api = ReturnType<typeof createApi>;

/**
 * A session that refreshes its own tokens through this API: the web app's, and the one
 * Electron's main process holds for the desktop app.
 */
/** The website's session over this API: the cookie refreshes it. */
export function webSession(options: Omit<HttpOptions, "client"> & { lock?: Lock; onSignedOut?: () => void }): CookieSession {
  const auth = authApi(new Http({ ...options, client: "web" }));
  return cookieSession({
    ...(options.lock === undefined ? {} : { lock: options.lock }),
    ...(options.onSignedOut === undefined ? {} : { onSignedOut: options.onSignedOut }),
    refresh: async () => {
      try {
        return (await auth.refresh()).tokens.access;
      } catch (err) {
        // No cookie, or a refused one: signed out. Offline is not a sign-out.
        if (err instanceof ApiError && err.kind === "http" && (err.status === 401 || err.status === 422 || err.betaClosed)) return null;
        throw err;
      }
    },
  });
}

export function selfRefreshingSession(options: HttpOptions & { store: TokenStore; lock?: Lock; onSignedOut?: () => void }): RefreshingSession {
  const auth = authApi(new Http(options));
  return refreshingSession({
    store: options.store,
    ...(options.lock === undefined ? {} : { lock: options.lock }),
    ...(options.onSignedOut === undefined ? {} : { onSignedOut: options.onSignedOut }),
    refresh: async (refreshToken) => {
      try {
        const { tokens } = await auth.refresh(refreshToken);
        // Only the website goes without one, and it never uses this session.
        return tokens.refresh === undefined ? null : { access: tokens.access, refresh: tokens.refresh };
      } catch (err) {
        // Refused (or no longer in the closed beta): the session is over. Anything else (offline) is not a sign-out.
        if (err instanceof ApiError && err.kind === "http" && (err.status === 401 || err.betaClosed)) return null;
        throw err;
      }
    },
  });
}
