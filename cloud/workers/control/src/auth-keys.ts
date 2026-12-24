// The access tokens' published keys, for UserDO (P5.1): a browser socket must be handed a
// fresh token within each token's life, and that token arrives over the socket, where the
// gateway can't see it. The same verification the gateway does at the upgrade
// (cloud/workers/gateway/src/authn.ts): signature, issuer, expiry and type, against
// PlatformDO's key set, cached per isolate. The epoch is AccountDO's: a sign-out closes the
// person's sockets at once (UserDO.revoke), and a token from before it dies when it expires.

import {
  type AccessClaims, AccessTokenError, keysFromJwks, UnknownAccessKeyError, verifyAccessToken, type WebCryptoKey,
} from "@swarm/crypto";
import { PLATFORM_NAME } from "./platform.ts";

/** Verifiers re-fetch at least this often; a staged key is promoted no sooner (platform.ts AUTH_KEYS). */
const KEYS_TTL_MS = 300_000;
/** A token naming a kid we don't have re-fetches at most this often. */
const UNKNOWN_KID_REFETCH_MS = 5_000;

let cache: { keys: ReadonlyMap<string, WebCryptoKey>; fetchedAt: number } | null = null;
let inFlight: Promise<ReadonlyMap<string, WebCryptoKey>> | null = null;

/** For tests: forget the cached keys. */
export function forgetAuthKeys(): void {
  cache = null;
  inFlight = null;
}

function fetchKeys(env: Pick<Env, "PLATFORM">): Promise<ReadonlyMap<string, WebCryptoKey>> {
  inFlight ??= (async () => {
    try {
      const keys = await keysFromJwks(await env.PLATFORM.getByName(PLATFORM_NAME).jwks());
      cache = { keys, fetchedAt: Date.now() };
      return keys;
    } finally {
      inFlight = null;
    }
  })();
  return inFlight;
}

/** The token's claims, or {@link AccessTokenError}. Throws something else only when the keys can't be had. */
export async function verifyAccess(token: string, env: Pick<Env, "PLATFORM" | "AUTH_ISSUER">): Promise<AccessClaims> {
  const verify = (keys: ReadonlyMap<string, WebCryptoKey>) => verifyAccessToken(token, { keys, issuer: env.AUTH_ISSUER });
  const keys = cache !== null && Date.now() - cache.fetchedAt < KEYS_TTL_MS ? cache.keys : await fetchKeys(env);
  try {
    return await verify(keys);
  } catch (err) {
    if (!(err instanceof UnknownAccessKeyError)) throw err;
    if (cache !== null && Date.now() - cache.fetchedAt < UNKNOWN_KID_REFETCH_MS) throw err;
    return verify(await fetchKeys(env));
  }
}

export { AccessTokenError };
