// Pinned to grants.json, as shared/tests/test_grant_vectors.py and
// aligner/tests/test_grant_vectors.py pin the Python verifiers.

import { parseClearance } from "@swarm/contracts";
import { vectors } from "@swarm/testing";
import { describe, expect, it } from "vitest";
import { fromHex, type GrantClaims, GrantError, keysFromJwks, signGrant, toBase64Url, UnknownKeyError, verifyGrant, type WebCryptoKey } from "../src/index.ts";

interface Jwk { kty: string; crv: string; x: string; kid: string; alg: string; use: string }
interface Grants {
  keys: Record<string, { seed: string; jwk: Jwk }>;
  jwks: { keys: Jwk[] };
  sign: { name: string; kid: string; claims: GrantClaims; token: string }[];
  verify: {
    context: { issuer: string; node_id: string; org_id: string; floor: string; leeway_seconds: number };
    cases: { name: string; token: string; outcome: "ok" | "unknown_key" | "refused"; floor?: string; claims?: GrantClaims }[];
  };
  jwks_parse: { name: string; jwks: unknown; kids: string[] }[];
}

const V = vectors("grants") as Grants;
const CTX = V.verify.context;

async function privateKey(kid: string): Promise<WebCryptoKey> {
  const entry = V.keys[kid];
  if (entry === undefined) throw new Error(`no key ${kid}`);
  const jwk = { kty: "OKP", crv: "Ed25519", x: entry.jwk.x, d: toBase64Url(fromHex(entry.seed)) };
  return crypto.subtle.importKey("jwk", jwk, "Ed25519", false, ["sign"]);
}

async function outcome(token: string, floor: string): Promise<[string, GrantClaims | undefined]> {
  try {
    const claims = await verifyGrant(token, {
      keys: await keysFromJwks(V.jwks), issuer: CTX.issuer, nodeId: CTX.node_id, orgId: CTX.org_id,
      floor: parseClearance(floor), leewaySeconds: CTX.leeway_seconds,
    });
    return ["ok", claims];
  } catch (err) {
    if (err instanceof UnknownKeyError) return ["unknown_key", undefined];
    if (err instanceof GrantError) return ["refused", undefined];
    throw err;
  }
}

describe("grants", () => {
  it.each(V.sign)("signs $name", async (c) => {
    expect(await signGrant(c.claims, await privateKey(c.kid), c.kid)).toBe(c.token);
  });

  it.each(V.verify.cases)("verifies $name", async (c) => {
    expect(await outcome(c.token, c.floor ?? CTX.floor)).toStrictEqual([c.outcome, c.claims]);
  });

  it.each(V.jwks_parse)("parses a JWKS: $name", async (c) => {
    expect([...(await keysFromJwks(c.jwks)).keys()].sort()).toStrictEqual(c.kids);
  });

  it("refuses a grant that expired beyond the leeway, and honours one within it", async () => {
    const c = V.sign.find((s) => s.name === "short lifetime");
    if (c === undefined) throw new Error("no short-lifetime vector");
    const options = {
      keys: await keysFromJwks(V.jwks), issuer: CTX.issuer, nodeId: CTX.node_id, orgId: CTX.org_id,
      floor: parseClearance(CTX.floor),
    };
    const at = (seconds: number): Date => new Date(seconds * 1000);
    await expect(verifyGrant(c.token, { ...options, now: at(c.claims.exp + 9) })).resolves.toBeDefined();
    await expect(verifyGrant(c.token, { ...options, now: at(c.claims.exp + 10) })).rejects.toBeInstanceOf(GrantError);
    await expect(verifyGrant(c.token, { ...options, now: at(c.claims.nbf - 10) })).resolves.toBeDefined();
    await expect(verifyGrant(c.token, { ...options, now: at(c.claims.nbf - 11) })).rejects.toBeInstanceOf(GrantError);
  });
});
