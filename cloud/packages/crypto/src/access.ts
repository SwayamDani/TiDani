// Access tokens, the twin of server/src/services/auth.py (RFC 0001 plan, P2.2):
// EdDSA JWTs the server signs and the gateway verifies with the published keys
// alone. Pinned to access_tokens.json in swarm_contracts/data/vectors, which the
// server's AuthService passes too.
//
// Verification here is signature, issuer, expiry and type. The epoch (revocation)
// needs the account and is the server's check, not the gateway's.
//
// From P7 the control Worker signs them (signAccessToken), byte for byte as the server did.

import { decodeProtectedHeader, errors, jwtVerify } from "jose";
import { pythonJson, toBase64Url, utf8Bytes } from "./encoding.ts";
import { ALGORITHM } from "./grants.ts";
import type { WebCryptoKey } from "./keys.ts";

/** The server's clock-skew allowance (`_LEEWAY_SECONDS`). */
export const ACCESS_LEEWAY_SECONDS = 30;

export interface AccessClaims {
  readonly iss: string;
  /** The account's id; the principal's name when it has no account (the superadmin). */
  readonly sub: string;
  readonly email: string;
  readonly role: string;
  /** The workspace at issue. Routing only: the server resolves it again. */
  readonly org?: string | null;
  readonly jur?: string;
  readonly epoch: number;
  readonly type: "access";
  readonly iat: number;
  readonly exp: number;
  readonly node_name?: string;
  readonly node_id?: string;
}

/**
 * An access token was refused. `detail` is what the server answers for the
 * same token (`{"detail": ...}` with a 401), so a client can't tell which of
 * the two refused it.
 */
export class AccessTokenError extends Error {
  override name = "AccessTokenError";
  constructor(
    readonly detail: "Invalid or malformed token" | "Token expired" | "Not an access token",
    reason: string,
  ) {
    super(reason);
  }
}

/** The token names a `kid` this verifier doesn't have. Refresh the key set and retry once. */
export class UnknownAccessKeyError extends AccessTokenError {
  override name = "UnknownAccessKeyError";
}

export interface AccessVerifyOptions {
  /** The server's published keys by `kid` (`/.well-known/swarm-auth-keys`). */
  readonly keys: ReadonlyMap<string, WebCryptoKey>;
  /** The expected `iss` (`AUTH_ISSUER`). */
  readonly issuer: string;
  readonly leewaySeconds?: number;
  readonly now?: Date;
}

/**
 * Sign an access token with `privateKey` (Ed25519) under `kid`: the server's header and claim
 * order, so a token signed here is the bytes `AuthService.issue_token` would have produced.
 * `node_name` and `node_id` go last, and only when set.
 */
export async function signAccessToken(claims: AccessClaims & { readonly orchestrator_id?: string | null }, privateKey: WebCryptoKey, kid: string): Promise<string> {
  const { iss, sub, email, role, org, jur, epoch, type, iat, exp, node_name, node_id } = claims;
  const body: Record<string, unknown> = {
    iss, sub, email, role, org: org ?? null, orchestrator_id: claims.orchestrator_id ?? org ?? null, jur, epoch, type, iat, exp,
  };
  if (node_name !== undefined) body["node_name"] = node_name;
  if (node_id !== undefined) body["node_id"] = node_id;
  const header = toBase64Url(utf8Bytes(pythonJson({ alg: ALGORITHM, kid, typ: "JWT" })));
  const payload = toBase64Url(utf8Bytes(pythonJson(body)));
  const signature = await crypto.subtle.sign("Ed25519", privateKey, utf8Bytes(`${header}.${payload}`));
  return `${header}.${payload}.${toBase64Url(new Uint8Array(signature))}`;
}

/** Whether `token` is signed with HS256: a token from before P2, which only the server can check. */
export function isLegacyToken(token: string): boolean {
  try {
    return decodeProtectedHeader(token).alg === "HS256";
  } catch {
    return false;
  }
}

function malformed(reason: string): AccessTokenError {
  return new AccessTokenError("Invalid or malformed token", reason);
}

export async function verifyAccessToken(token: string, options: AccessVerifyOptions): Promise<AccessClaims> {
  let header: ReturnType<typeof decodeProtectedHeader>;
  try {
    header = decodeProtectedHeader(token);
  } catch {
    throw malformed("malformed token");
  }
  if (header.alg !== ALGORITHM) throw malformed(`refused algorithm ${JSON.stringify(header.alg)}`);
  const kid: unknown = header.kid;
  if (typeof kid !== "string" || kid === "") throw malformed("token has no key id");
  const key = options.keys.get(kid);
  if (key === undefined) throw new UnknownAccessKeyError("Invalid or malformed token", `unknown key id ${JSON.stringify(kid)}`);

  let payload: Record<string, unknown>;
  try {
    ({ payload } = await jwtVerify(token, key, {
      algorithms: [ALGORITHM],
      issuer: options.issuer,
      clockTolerance: options.leewaySeconds ?? ACCESS_LEEWAY_SECONDS,
      requiredClaims: ["iss", "exp", "iat", "sub", "email", "epoch", "type"],
      ...(options.now === undefined ? {} : { currentDate: options.now }),
    }));
  } catch (err) {
    if (err instanceof errors.JWTExpired) throw new AccessTokenError("Token expired", "expired");
    if (err instanceof errors.JOSEError) throw malformed(`invalid token: ${err.code}`);
    throw err;
  }

  const { sub, email, role, epoch, type, iat, exp } = payload;
  if (typeof sub !== "string" || typeof email !== "string" || typeof role !== "string"
    || typeof epoch !== "number" || !Number.isInteger(epoch)
    || typeof iat !== "number" || typeof exp !== "number") {
    throw malformed("claims are malformed");
  }
  if (type !== "access") throw new AccessTokenError("Not an access token", `type ${JSON.stringify(type)}`);
  return payload as unknown as AccessClaims;
}
