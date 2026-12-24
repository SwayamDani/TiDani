// The admin Worker: nothing passes without Access's JWT, verified here; then control's AdminApi.

import { env } from "cloudflare:workers";
import { createLocalJWKSet, exportJWK, generateKeyPair, SignJWT } from "jose";
import { beforeAll, describe, expect, it } from "vitest";
import worker, { useAccessKeys } from "../src/index.ts";

const TEAM = "swarm-test.cloudflareaccess.com";
let sign: (claims: Record<string, unknown>, options?: { aud?: string; iss?: string; exp?: string }) => Promise<string>;

beforeAll(async () => {
  const { publicKey, privateKey } = await generateKeyPair("RS256");
  const jwk = { ...(await exportJWK(publicKey)), kid: "k1", alg: "RS256" };
  useAccessKeys(TEAM, createLocalJWKSet({ keys: [jwk] }));
  sign = (claims, options = {}) => new SignJWT(claims).setProtectedHeader({ alg: "RS256", kid: "k1" })
    .setIssuer(options.iss ?? `https://${TEAM}`).setAudience(options.aud ?? "admin-aud").setIssuedAt().setExpirationTime(options.exp ?? "5m").sign(privateKey);
});

async function call(method: string, path: string, token?: string) {
  const headers: Record<string, string> = token === undefined ? {} : { "Cf-Access-Jwt-Assertion": token };
  const r = await worker.fetch(new Request(`https://admin.swarm.test${path}`, { method, headers }), env);
  return { status: r.status, json: await r.json() };
}

describe("the admin Worker", () => {
  it("refuses a request without Access's JWT, or with one for another application, issuer, or expired", async () => {
    expect((await call("GET", "/orgs")).status).toBe(403);
    expect((await call("GET", "/orgs", await sign({ email: "ops@example.com" }, { aud: "another-app" }))).status).toBe(403);
    expect((await call("GET", "/orgs", await sign({ email: "ops@example.com" }, { iss: "https://evil.cloudflareaccess.com" }))).status).toBe(403);
    expect((await call("GET", "/orgs", await sign({ email: "ops@example.com" }, { exp: "-1m" }))).status).toBe(403);
    expect((await call("GET", "/orgs", await sign({}))).status).toBe(403);
  });

  it("calls control's AdminApi as the operator Access verified", async () => {
    const token = await sign({ email: "ops@example.com" });
    expect(await call("GET", "/orgs?after=abc", token)).toEqual({ status: 200, json: { operator: "ops@example.com", call: "orgs", after: "abc" } });
    const org = "6f1c2a4e-8b3d-4c5e-9f70-1a2b3c4d5e6f";
    expect((await call("GET", `/orgs/${org}`, token)).json).toEqual({ operator: "ops@example.com", call: "org", orgId: org });
    expect((await call("GET", "/orgs/00000000-0000-4000-8000-000000000000", token)).status).toBe(404);
    expect((await call("GET", "/accounts?email=a@b.test", token)).json).toMatchObject({ call: "account", email: "a@b.test" });
    expect((await call("GET", "/accounts", token)).status).toBe(422);
    expect((await call("GET", "/auth-keys", token)).json).toMatchObject({ call: "authKeys" });
    expect((await call("POST", "/auth-keys/rotate", token)).json).toMatchObject({ call: "rotateAuthKeys" });
    expect((await call("POST", `/orgs/${org}/routing-key/rotate`, token)).json).toEqual({ operator: "ops@example.com", call: "rotateRoutingKey", orgId: org });
    expect((await call("POST", "/orgs/00000000-0000-4000-8000-000000000000/routing-key/rotate", token)).status).toBe(404);
    expect((await call("GET", `/orgs/${org}/routing-key/rotate`, token)).status).toBe(404);
    expect(await call("POST", "/reconcile", token)).toMatchObject({ status: 202 });
    expect((await call("GET", "/nope", token)).status).toBe(404);
  });
});
