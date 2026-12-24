// Pinned to access_tokens.json, as server/tests/test_access_token_vectors.py
// pins the server's AuthService.

import { vectors } from "@swarm/testing";
import { decodeProtectedHeader } from "jose";
import { describe, expect, it } from "vitest";
import {
  type AccessClaims, AccessTokenError, fromHex, isLegacyToken, keysFromJwks, signAccessToken, toBase64Url,
  UnknownAccessKeyError, verifyAccessToken,
} from "../src/index.ts";

type Outcome = "ok" | "expired" | "not_access" | "unknown_key" | "refused";
interface AccessTokens {
  keys: Record<string, { seed: string; jwk: { x: string } }>;
  jwks: unknown;
  verify: {
    context: { issuer: string; leeway_seconds: number };
    cases: { name: string; token: string; outcome: Outcome; claims?: AccessClaims }[];
  };
}

const V = vectors("access_tokens") as AccessTokens;
const CTX = V.verify.context;

async function outcome(token: string): Promise<[Outcome, AccessClaims | string]> {
  try {
    const claims = await verifyAccessToken(token, {
      keys: await keysFromJwks(V.jwks), issuer: CTX.issuer, leewaySeconds: CTX.leeway_seconds,
    });
    return ["ok", claims];
  } catch (err) {
    if (err instanceof UnknownAccessKeyError) return ["unknown_key", err.detail];
    if (err instanceof AccessTokenError) {
      const kind: Outcome = err.detail === "Token expired" ? "expired"
        : err.detail === "Not an access token" ? "not_access" : "refused";
      return [kind, err.detail];
    }
    throw err;
  }
}

describe("access tokens (vectors)", () => {
  for (const c of V.verify.cases) {
    it(c.name, async () => {
      const [got, detail] = await outcome(c.token);
      expect(got).toBe(c.outcome);
      if (c.outcome === "ok") expect(detail).toEqual(c.claims);
      if (c.outcome === "unknown_key") expect(detail).toBe("Invalid or malformed token");
    });
  }
});

describe("access tokens", () => {
  const member = V.verify.cases.find((c) => c.name === "member");
  const memberClaims = member?.claims;
  if (member === undefined || memberClaims === undefined) throw new Error("the vectors have no member token");

  it("honours the leeway around expiry", async () => {
    const keys = await keysFromJwks(V.jwks);
    const justAfter = new Date((memberClaims.exp + 20) * 1000);
    const tooLate = new Date((memberClaims.exp + 40) * 1000);
    const opts = { keys, issuer: CTX.issuer, leewaySeconds: CTX.leeway_seconds };
    await expect(verifyAccessToken(member.token, { ...opts, now: justAfter })).resolves.toMatchObject({ type: "access" });
    await expect(verifyAccessToken(member.token, { ...opts, now: tooLate })).rejects.toMatchObject({ detail: "Token expired" });
  });

  it("tells a legacy HS256 token from ours", () => {
    const hs256 = V.verify.cases.find((c) => c.name === "HS256");
    expect(hs256 && isLegacyToken(hs256.token)).toBe(true);
    expect(isLegacyToken(member.token)).toBe(false);
    expect(isLegacyToken("not-a-jwt")).toBe(false);
  });
});

describe("signAccessToken (vectors)", () => {
  // Ed25519 is deterministic: the server's claims, signed here, are the server's token.
  for (const c of V.verify.cases.filter((c) => c.outcome === "ok")) {
    it(`re-signs ${c.name} to the server's bytes`, async () => {
      const header = decodeProtectedHeader(c.token) as { kid: string };
      const entry = V.keys[header.kid];
      if (entry === undefined) throw new Error(`no key ${header.kid}`);
      const key = await crypto.subtle.importKey(
        "jwk", { kty: "OKP", crv: "Ed25519", x: entry.jwk.x, d: toBase64Url(fromHex(entry.seed)) }, "Ed25519", false, ["sign"],
      );
      expect(await signAccessToken(c.claims as AccessClaims, key, header.kid)).toBe(c.token);
    });
  }
});
