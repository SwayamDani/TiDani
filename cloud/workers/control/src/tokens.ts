// Access tokens signed in control (implementation plan P7): with PlatformDO's active auth key,
// fetched at most once a minute per isolate (SIGNER_TTL_SECONDS), so a sign-in never waits on
// the one object. The claims are the server's (services/auth.py issue_token): `sub` the
// account's id, `email`, `role`, `org` and `orchestrator_id` the one workspace, `jur`,
// `epoch` the account's (AccountDO), `type` "access".

import { type AccessClaims, fromBase64, signAccessToken, type WebCryptoKey } from "@swarm/crypto";
import type { Jurisdiction } from "./directory.ts";
import { ACCESS_TOKEN_TTL_SECONDS, PLATFORM_NAME, SIGNER_TTL_SECONDS } from "./platform.ts";

let signer: { kid: string; key: WebCryptoKey; until: number } | null = null;
let fetching: Promise<{ kid: string; key: WebCryptoKey }> | null = null;

/** For tests: forget the key this isolate signs with. */
export function forgetSigner(): void {
  signer = null;
  fetching = null;
}

const b64url = (standard: string): string => standard.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");

async function signingKey(env: Pick<Env, "PLATFORM">): Promise<{ kid: string; key: WebCryptoKey }> {
  if (signer !== null && Date.now() < signer.until) return signer;
  fetching ??= (async () => {
    try {
      const { kid, seed, publicKey } = await env.PLATFORM.getByName(PLATFORM_NAME).signingSeed();
      if (fromBase64(seed) === null || fromBase64(publicKey) === null) throw new Error("auth key: not base64");
      const key = await crypto.subtle.importKey(
        "jwk", { kty: "OKP", crv: "Ed25519", d: b64url(seed), x: b64url(publicKey) }, "Ed25519", false, ["sign"],
      );
      signer = { kid, key, until: Date.now() + SIGNER_TTL_SECONDS * 1000 };
      return signer;
    } finally {
      fetching = null;
    }
  })();
  return fetching;
}

export interface Subject {
  readonly userId: string;
  readonly email: string;
  readonly orgId: string | null;
  readonly jurisdiction: Jurisdiction;
  readonly epoch: number;
  /** "member" for a person (the only role a sign-in issues); the claim is a label, never authority. */
  readonly role?: string;
}

/** A person's access token, valid ACCESS_TOKEN_TTL_SECONDS. */
export async function issueAccess(env: Pick<Env, "PLATFORM" | "AUTH_ISSUER">, subject: Subject, now = Date.now()): Promise<string> {
  const { kid, key } = await signingKey(env);
  const iat = Math.floor(now / 1000);
  const claims: AccessClaims = {
    iss: env.AUTH_ISSUER, sub: subject.userId, email: subject.email, role: subject.role ?? "member",
    org: subject.orgId, jur: subject.jurisdiction, epoch: subject.epoch, type: "access", iat, exp: iat + ACCESS_TOKEN_TTL_SECONDS,
  };
  return signAccessToken(claims, key, kid);
}
