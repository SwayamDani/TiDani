// A fake control Worker behind the gateway (it publishes the access tokens' keys, as
// PlatformDO does through it, and records what else reaches it), access tokens signed by a key
// it publishes, and accounts in the directory for them.

import { toBase64Url } from "@swarm/crypto";
import { env } from "cloudflare:workers";
import { vi } from "vitest";
import { forgetKeys } from "../src/authn.ts";

export const ISSUER = "swarm-server";
export const WEB = "https://app.example.com";
export const USER = "3e2d1c0b-a987-4654-b321-0fedcba98765";
export const ORG = "6f1c2a4e-8b3d-4c5e-9f70-1a2b3c4d5e6f";

interface SigningKey {
  kid: string;
  privateKey: CryptoKey;
  jwk: JsonWebKey;
}

async function newKey(kid: string): Promise<SigningKey> {
  const pair = (await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"])) as CryptoKeyPair;
  const jwk = (await crypto.subtle.exportKey("jwk", pair.publicKey)) as JsonWebKey;
  return { kid, privateKey: pair.privateKey, jwk };
}

const utf8 = (text: string) => new TextEncoder().encode(text);

export async function sign(key: SigningKey, claims: Record<string, unknown>, header: Record<string, unknown> = {}): Promise<string> {
  const h = toBase64Url(utf8(JSON.stringify({ alg: "EdDSA", kid: key.kid, typ: "JWT", ...header })));
  const p = toBase64Url(utf8(JSON.stringify(claims)));
  const signature = await crypto.subtle.sign("Ed25519", key.privateKey, utf8(`${h}.${p}`));
  return `${h}.${p}.${toBase64Url(new Uint8Array(signature))}`;
}

export function claims(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  const now = Math.floor(Date.now() / 1000);
  return {
    iss: ISSUER, sub: USER, email: "alice@example.com", role: "member", org: ORG, jur: "default", epoch: 0, type: "access",
    iat: now, exp: now + 600, ...overrides,
  };
}

/** What reached the fake control Worker. */
export interface Seen {
  method: string;
  url: URL;
  headers: Headers;
  body: string;
}

export interface Control {
  fetcher: Fetcher;
  /** Requests that reached control, its key fetches excluded. */
  seen: Seen[];
  keyFetches: number;
  /** Turnstile siteverify calls, by the token sent. */
  turnstile: string[];
  key: SigningKey;
  /** Publish another key (PlatformDO's rotation). */
  stage(kid: string): Promise<SigningKey>;
  /** How control answers a request that reaches it. */
  respond: (seen: Seen) => Response | Promise<Response>;
  token(overrides?: Record<string, unknown>): Promise<string>;
}

export async function fakeControl(): Promise<Control> {
  forgetKeys();
  const published: SigningKey[] = [await newKey("ak-test")];
  const control: Control = {
    seen: [],
    keyFetches: 0,
    turnstile: [],
    key: published[0] as SigningKey,
    async stage(kid) {
      const key = await newKey(kid);
      published.push(key);
      return key;
    },
    respond: () => Response.json({ ok: true }, { headers: { "X-From-Control": "yes" } }),
    token(overrides = {}) {
      return sign(control.key, claims(overrides));
    },
    fetcher: {
      async fetch(input: RequestInfo | URL, init?: RequestInit) {
        const request = new Request(input, init);
        const url = new URL(request.url);
        // The gateway's own key fetch carries no forwarded address; a client's request does.
        if (url.pathname === "/.well-known/swarm-auth-keys" && !request.headers.has("X-Forwarded-For")) {
          control.keyFetches += 1;
          return Response.json({ keys: published.map((k) => ({ ...k.jwk, kid: k.kid, alg: "EdDSA", use: "sig" })) });
        }
        const seen = { method: request.method, url, headers: request.headers, body: await request.text() };
        control.seen.push(seen);
        return control.respond(seen);
      },
    } as unknown as Fetcher,
  };
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    if (url.hostname === "challenges.cloudflare.com") {
      const form = await request.formData();
      const sent = form.get("response");
      const response = typeof sent === "string" ? sent : "";
      control.turnstile.push(response);
      return Response.json({ success: response === "human" });
    }
    throw new Error(`unexpected fetch to ${url.origin}`);
  });
  return control;
}

export function testEnv(control: Control, overrides: Partial<Env> = {}): Env {
  return { ...env, AUTH_ISSUER: ISSUER, CONTROL: control.fetcher, ...overrides };
}

/** An account in the directory, in `org` (live) or none, active or in its deletion's grace. */
export async function account(userId = USER, orgId: string | null = ORG, status: "active" | "deleted_grace" = "active", orgStatus = "active"): Promise<void> {
  if (orgId !== null) {
    await env.DIRECTORY.prepare("INSERT INTO org_index (org_id, status) VALUES (?, ?) ON CONFLICT (org_id) DO UPDATE SET status = excluded.status")
      .bind(orgId, orgStatus).run();
  }
  await env.DIRECTORY.prepare(
    "INSERT INTO account_index (email_bidx, user_id, org_id, status, created_at) VALUES (?, ?, ?, ?, 0)"
    + " ON CONFLICT (user_id) DO UPDATE SET org_id = excluded.org_id, status = excluded.status",
  ).bind(userId.replace(/-/g, "").padEnd(64, "0"), userId, orgId, status).run();
}
