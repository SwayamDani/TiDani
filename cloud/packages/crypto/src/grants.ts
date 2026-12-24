// Grants, the twin of swarm_contracts.grants: the EdDSA-signed statement that
// one user may read one node at one level. Pinned to grants.json in
// swarm_contracts/data/vectors, which the server, the aligner and this pass.

import { type Clearance, clearanceScore, nodeProtocolV2 } from "@swarm/contracts";
import { decodeProtectedHeader, errors, importJWK, jwtVerify } from "jose";
import { pythonJson, toBase64Url, utf8Bytes } from "./encoding.ts";
import type { WebCryptoKey } from "./keys.ts";

export const ALGORITHM = "EdDSA";
export const DEFAULT_LEEWAY_SECONDS = 10;

export type GrantClaims = nodeProtocolV2.GrantClaims;

/** A grant was refused. The message is safe to log; never send it to a client. */
export class GrantError extends Error {
  override name = "GrantError";
}

/** The grant names a `kid` this verifier doesn't have. Refresh the key set and retry once. */
export class UnknownKeyError extends GrantError {
  override name = "UnknownKeyError";
}

/**
 * Encode and sign a grant, byte for byte as PyJWT does: header `{alg,kid,typ}`,
 * claims in GrantClaims field order, Python's JSON, base64url without padding.
 */
export async function signGrant(claims: GrantClaims, privateKey: WebCryptoKey, kid: string): Promise<string> {
  const { iss, aud, org, sub, lvl, sid, jti, iat, nbf, exp } = claims;
  const header = toBase64Url(utf8Bytes(pythonJson({ alg: ALGORITHM, kid, typ: "JWT" })));
  const payload = toBase64Url(utf8Bytes(pythonJson({ iss, aud, org, sub, lvl, sid, jti, iat, nbf, exp })));
  const signature = await crypto.subtle.sign("Ed25519", privateKey, utf8Bytes(`${header}.${payload}`));
  return `${header}.${payload}.${toBase64Url(new Uint8Array(signature))}`;
}

export interface VerifyOptions {
  /** The issuer's public keys by `kid`. */
  readonly keys: ReadonlyMap<string, WebCryptoKey>;
  /** The expected `iss`. */
  readonly issuer: string;
  /** This node's id; must equal `aud`. */
  readonly nodeId: string;
  /** This node's org; must equal `org`. */
  readonly orgId: string;
  /** This node's minimum clearance; a grant below it is refused. */
  readonly floor: Clearance;
  /** Clock skew tolerated on `nbf` / `exp`. */
  readonly leewaySeconds?: number;
  readonly now?: Date;
}

/**
 * Verify a grant for this node and return its claims. Throws
 * {@link UnknownKeyError} for a `kid` not in `keys`, {@link GrantError} for
 * any other reason it must not be honoured.
 */
export async function verifyGrant(token: string, options: VerifyOptions): Promise<GrantClaims> {
  let header: ReturnType<typeof decodeProtectedHeader>;
  try {
    header = decodeProtectedHeader(token);
  } catch {
    throw new GrantError("malformed grant");
  }
  // Only EdDSA: an `alg: none` token, or HS256 keyed with the public key, never reaches a key.
  if (header.alg !== ALGORITHM) throw new GrantError(`refused algorithm ${JSON.stringify(header.alg)}`);
  const kid: unknown = header.kid;
  if (typeof kid !== "string" || kid === "") throw new GrantError("grant has no key id");
  const key = options.keys.get(kid);
  if (key === undefined) throw new UnknownKeyError(`unknown key id ${JSON.stringify(kid)}`);

  let payload: unknown;
  try {
    ({ payload } = await jwtVerify(token, key, {
      algorithms: [ALGORITHM],
      issuer: options.issuer,
      audience: options.nodeId,
      clockTolerance: options.leewaySeconds ?? DEFAULT_LEEWAY_SECONDS,
      requiredClaims: ["iss", "aud", "exp", "nbf", "iat", "sub"],
      ...(options.now === undefined ? {} : { currentDate: options.now }),
    }));
  } catch (err) {
    if (err instanceof errors.JOSEError) throw new GrantError(`invalid grant: ${err.code}`);
    throw err;
  }

  const parsed = nodeProtocolV2.GrantClaimsSchema.safeParse(payload);
  if (!parsed.success) throw new GrantError(`grant claims are malformed: ${String(parsed.error.issues.length)} error(s)`);
  const claims = parsed.data;
  if (claims.org !== options.orgId) throw new GrantError("grant is for another org");
  if (clearanceScore(claims.lvl) < clearanceScore(options.floor)) {
    throw new GrantError(`grant level ${claims.lvl} is below this node's floor ${options.floor}`);
  }
  return claims;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** `{kid: public key}` from a JWKS document, skipping anything that isn't an Ed25519 public signing key. */
export async function keysFromJwks(jwks: unknown): Promise<Map<string, WebCryptoKey>> {
  const out = new Map<string, WebCryptoKey>();
  const entries = isRecord(jwks) && Array.isArray(jwks["keys"]) ? (jwks["keys"] as unknown[]) : [];
  for (const entry of entries) {
    if (!isRecord(entry)) continue;
    // An absent alg is accepted; a present one must be EdDSA (null included, as in Python).
    const alg = "alg" in entry ? entry["alg"] : ALGORITHM;
    if (entry["kty"] !== "OKP" || entry["crv"] !== "Ed25519" || alg !== ALGORITHM) continue;
    const kid = entry["kid"];
    if (typeof kid !== "string" || kid === "") continue;
    // A private JWK parses to a private key in Python, which is then skipped.
    if ("d" in entry) continue;
    // A malformed key raises in Python (from_jwk) rather than being skipped.
    const x = entry["x"];
    if (typeof x !== "string") throw new GrantError(`malformed key ${JSON.stringify(kid)}`);
    const key = await importJWK({ kty: "OKP", crv: "Ed25519", x }, ALGORITHM);
    if (key instanceof Uint8Array) continue; // a symmetric key, never for OKP
    out.set(kid, key);
  }
  return out;
}
