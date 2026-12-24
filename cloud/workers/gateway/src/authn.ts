// P2.3: verify the access token at the edge and refuse a bad one before it goes further. The
// keys are PlatformDO's (published through control, P7). A verified token's subject is the
// caller control is told of; nothing a client sends names one. The epoch is AccountDO's: a
// sign-out closes the person's sockets at once, control checks it on the routes that change
// something, and a token from before it dies here when it expires (10 minutes at most).
//
// A request with no credential passes: whether it needs one is control's business.

import {
  type AccessClaims, AccessTokenError, keysFromJwks, UnknownAccessKeyError, verifyAccessToken, type WebCryptoKey,
} from "@swarm/crypto";
import { SOCKET_REFUSED } from "@swarm/contracts";
import type { Config } from "./config.ts";
import { isAccessTokenWebSocket, readsBearer } from "./routes.ts";
import { refusedSocket } from "./socket-refusal.ts";

/** Paths that take the access token in the query string (a browser redirect can't send a header). */
const QUERY_TOKEN_PATHS: ReadonlySet<string> = new Set(["/connectors/gdrive/oauth/start"]);

export type Verdict =
  | { readonly kind: "none" }
  | { readonly kind: "ok"; readonly claims: AccessClaims }
  | { readonly kind: "refused"; readonly detail: AccessTokenError["detail"] };

export function isWebSocket(request: Request): boolean {
  return request.headers.get("Upgrade")?.toLowerCase() === "websocket";
}

/**
 * The access token this request carries, read as the server's `_extract_ws_token` and
 * `get_claims` read it; null where its handler reads none (a bad one there is not ours to
 * refuse) or none was sent.
 */
export function credentialOf(request: Request, url: URL): string | null {
  if (isWebSocket(request)) {
    if (!isAccessTokenWebSocket(url.pathname)) return null;
    const offered = request.headers.get("Sec-WebSocket-Protocol")?.split(",")[0]?.trim();
    if (offered) return offered;
    return url.searchParams.get("token") || null;
  }
  if (request.method === "GET" && QUERY_TOKEN_PATHS.has(url.pathname)) return url.searchParams.get("token") || null;
  if (!readsBearer(request.method, url.pathname)) return null;
  const authorization = request.headers.get("Authorization");
  return authorization?.startsWith("Bearer ") ? authorization.slice("Bearer ".length) : null;
}

// --- PlatformDO's published keys, cached per isolate --------------------------------------

/** Verifiers re-fetch at least this often; a staged key is promoted no sooner (control's AUTH_KEYS). */
const KEYS_TTL_MS = 300_000;
/** A token naming a kid we don't have re-fetches at most this often. */
const UNKNOWN_KID_REFETCH_MS = 5_000;

interface KeyCache {
  keys: ReadonlyMap<string, WebCryptoKey>;
  fetchedAt: number;
}

let cache: KeyCache | null = null;
let inFlight: Promise<KeyCache> | null = null;

/** For tests: forget the cached keys. */
export function forgetKeys(): void {
  cache = null;
  inFlight = null;
}

async function fetchKeys(control: Fetcher): Promise<KeyCache> {
  inFlight ??= (async () => {
    try {
      const response = await control.fetch("https://control.internal/.well-known/swarm-auth-keys", { headers: { Accept: "application/json" } });
      if (!response.ok) throw new Error(`auth keys: HTTP ${String(response.status)}`);
      cache = { keys: await keysFromJwks(await response.json()), fetchedAt: Date.now() };
      return cache;
    } finally {
      inFlight = null;
    }
  })();
  return inFlight;
}

async function currentKeys(control: Fetcher): Promise<ReadonlyMap<string, WebCryptoKey>> {
  if (cache !== null && Date.now() - cache.fetchedAt < KEYS_TTL_MS) return cache.keys;
  return (await fetchKeys(control)).keys;
}

// --- The verdict --------------------------------------------------------------------------

export async function authenticate(token: string | null, config: Config, control: Fetcher): Promise<Verdict> {
  if (token === null) return { kind: "none" };
  const verify = async (keys: ReadonlyMap<string, WebCryptoKey>) =>
    verifyAccessToken(token, { keys, issuer: config.issuer });
  try {
    return { kind: "ok", claims: await verify(await currentKeys(control)) };
  } catch (err) {
    if (err instanceof UnknownAccessKeyError) {
      // Maybe a key staged since we last looked: look again, once, unless we just did.
      if (cache !== null && Date.now() - cache.fetchedAt < UNKNOWN_KID_REFETCH_MS) return { kind: "refused", detail: err.detail };
      try {
        return { kind: "ok", claims: await verify((await fetchKeys(control)).keys) };
      } catch (retry) {
        if (retry instanceof AccessTokenError) return { kind: "refused", detail: retry.detail };
        throw retry;
      }
    }
    if (err instanceof AccessTokenError) return { kind: "refused", detail: err.detail };
    throw err;
  }
}

/** The sockets a browser opens: the question socket and a node's log. */
const BROWSER_SOCKET = /^\/relay\/(ws|nodes\/[^/]+\/logs)$/;

/**
 * A token refused: 401 with `{detail}`. A browser's socket is closed with 4003 and the
 * detail, so it can refresh and reconnect; any other socket handshake gets 403.
 */
export function refusal(request: Request, detail: string): Response {
  if (isWebSocket(request)) {
    return BROWSER_SOCKET.test(new URL(request.url).pathname) ? refusedSocket(request, SOCKET_REFUSED.badToken, detail) : new Response(null, { status: 403 });
  }
  return Response.json({ detail }, { status: 401 });
}
