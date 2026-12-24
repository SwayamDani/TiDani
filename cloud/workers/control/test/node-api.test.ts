// P7: node registration, and a node's own calls signed by its device key (no bearer token).

import { CONNECT_AUDIENCE, CONNECT_TYPE, encodePublicKey, keysFromJwks, NODE_API_AUDIENCE, toBase64Url, verifyAccessToken } from "@swarm/crypto";
import { env, exports } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { accountById } from "../src/directory.ts";
import type { Mail } from "../src/mail.ts";
import { PLATFORM_NAME } from "../src/platform.ts";
import { forgetSigner } from "../src/tokens.ts";

let mails: Mail[] = [];
beforeEach(() => {
  mails = [];
  vi.spyOn(env.EMAIL, "send").mockImplementation((m: unknown) => {
    mails.push(m as Mail);
    return Promise.resolve({} as QueueSendResponse);
  });
});
afterEach(() => {
  vi.restoreAllMocks();
  forgetSigner();
});

type Json = Record<string, unknown>;
const utf8 = (text: string) => new TextEncoder().encode(text);
const fresh = (tag: string) => `${tag}-${crypto.randomUUID().slice(0, 8)}@example.com`;

async function http(method: string, path: string, body?: unknown, headers: Record<string, string> = {}): Promise<{ status: number; json: Json }> {
  const init: RequestInit = { method, headers: { "Content-Type": "application/json", ...headers } };
  if (body !== undefined) init.body = JSON.stringify(body);
  const r = await exports.default.fetch(`https://control.internal${path}`, init);
  const text = await r.text();
  return { status: r.status, json: text === "" ? {} : JSON.parse(text) as Json };
}

async function as(token: unknown): Promise<Record<string, string>> {
  const jwks = await env.PLATFORM.getByName(PLATFORM_NAME).jwks();
  const c = await verifyAccessToken(String(token), { keys: await keysFromJwks(jwks), issuer: env.AUTH_ISSUER });
  const row = await accountById(env.DIRECTORY, c.sub);
  return { "X-Swarm-User": c.sub, "X-Swarm-Org": row?.org_id ?? "", "X-Swarm-Email": c.email, "X-Swarm-Epoch": String(c.epoch) };
}

async function owner() {
  const email = fresh("owner");
  const checkout = await http("POST", "/billing/checkout", { email, password: "correct horse", plan: "starter" });
  const confirm = await http("POST", "/billing/confirm", { subscription_id: checkout.json["subscription_id"], company_name: "Acme" }, await as(checkout.json["token"]));
  return { email, token: confirm.json["token"] };
}

async function deviceKey() {
  const pair = (await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"])) as CryptoKeyPair;
  return { pair, public: encodePublicKey(new Uint8Array((await crypto.subtle.exportKey("raw", pair.publicKey)) as ArrayBuffer)) };
}

async function sign(pair: CryptoKeyPair, claims: Json): Promise<string> {
  const h = toBase64Url(utf8(JSON.stringify({ alg: "EdDSA", typ: CONNECT_TYPE })));
  const p = toBase64Url(utf8(JSON.stringify(claims)));
  return `${h}.${p}.${toBase64Url(new Uint8Array(await crypto.subtle.sign("Ed25519", pair.privateKey, utf8(`${h}.${p}`))))}`;
}

/** A registered node: its ids, and a fresh signed token per call. */
async function node(o: Awaited<ReturnType<typeof owner>>, name = "laptop") {
  const key = await deviceKey();
  const reg = await http("POST", "/aligner/register", { node_name: name, device_public_key: key.public }, await as(o.token));
  expect(reg.status).toBe(200);
  const orgId = String(reg.json["orchestrator_id"]);
  const nodeId = String(reg.json["node_id"]);
  const token = (overrides: Json = {}) => {
    const now = Math.floor(Date.now() / 1000);
    return sign(key.pair, { aud: NODE_API_AUDIENCE, sub: nodeId, org: orgId, jti: crypto.randomUUID().replace(/-/g, ""), iat: now, exp: now + 60, ...overrides });
  };
  const headers = async (t?: string) => ({ "X-Swarm-Org": orgId, "X-Swarm-Node": nodeId, Authorization: `Bearer ${t ?? await token()}` });
  return { reg: reg.json, orgId, nodeId, token, headers };
}

describe("registration", () => {
  it("makes the caller's node with its device key, and answers without a bearer token", async () => {
    const o = await owner();
    const n = await node(o);
    expect(n.reg).toEqual({
      orchestrator_id: n.orgId, grant_issuer: "swarm-server", grant_keys_path: `/.well-known/swarm-grant-keys/${n.orgId}`,
      node_id: n.nodeId, node_name: "laptop", role: "admin", clearance: "ZZ", min_clearance: "A", scope: "company", device_key: true,
    });
    // Again, the same node: an upsert.
    const again = await http("POST", "/aligner/register", { node_name: "laptop" }, await as(o.token));
    expect(again.json["node_id"]).toBe(n.nodeId);
    expect((await http("GET", "/relay/nodes", undefined, await as(o.token))).json).toEqual([
      {
        name: "laptop", status: "offline", sources: [], compute_score: 0, min_clearance: "A", scope: "company", owned_by_caller: true, description: "",
        node_id: n.nodeId, kind: "computer", owner: o.email,
      },
    ]);
  });

  it("refuses a bad key, a taken name, and someone in no workspace", async () => {
    const o = await owner();
    await node(o, "shared-name");
    expect((await http("POST", "/aligner/register", { node_name: "x", device_public_key: "not-a-key" }, await as(o.token))).status).toBe(422);
    const reg = await http("POST", "/auth/register", { email: fresh("solo"), password: "correct horse" });
    expect(await http("POST", "/aligner/register", { node_name: "x" }, await as(reg.json["token"])))
      .toEqual({ status: 403, json: { detail: "Not authorised for any swarm" } });
    // A member of the same workspace can't take the owner's node's name.
    const email = fresh("member");
    await http("POST", "/relay/workspace-users/add", { email }, await as(o.token));
    const invite = mails.find((m) => m.kind === "invite" && m.to === email);
    if (invite?.kind !== "invite") throw new Error("no invite");
    const accepted = await http("POST", "/auth/accept-invite", { token: new URL(invite.joinUrl).searchParams.get("token"), password: "correct horse" });
    expect(await http("POST", "/aligner/register", { node_name: "shared-name" }, await as(accepted.json["token"])))
      .toEqual({ status: 409, json: { detail: "Node name 'shared-name' is already taken in this workspace" } });
  });
});

describe("a node's own calls", () => {
  it("verifies with a token its device key signed, once, for the API audience only", async () => {
    const o = await owner();
    const n = await node(o);
    const t = await n.token();
    expect((await http("POST", "/aligner/verify", { orchestrator_id: n.orgId }, await n.headers(t))).json).toEqual({ valid: true, node_id: n.nodeId, node_name: "laptop" });
    // The same token again is a replay.
    expect((await http("POST", "/aligner/verify", { orchestrator_id: n.orgId }, await n.headers(t))).json).toEqual({ valid: false });
    expect((await http("POST", "/aligner/verify", { orchestrator_id: n.orgId }, await n.headers(await n.token({ aud: CONNECT_AUDIENCE })))).json).toEqual({ valid: false });
    expect((await http("POST", "/aligner/verify", { orchestrator_id: crypto.randomUUID() }, await n.headers())).json).toEqual({ valid: false });
    const other = await deviceKey();
    const forged = await sign(other.pair, { aud: NODE_API_AUDIENCE, sub: n.nodeId, org: n.orgId, jti: "f".repeat(32), iat: Math.floor(Date.now() / 1000), exp: Math.floor(Date.now() / 1000) + 60 });
    expect((await http("POST", "/aligner/verify", { orchestrator_id: n.orgId }, await n.headers(forged))).json).toEqual({ valid: false });
  });

  it("pulls its rules with a signed token, under either prefix; an unsigned call is refused", async () => {
    const o = await owner();
    const n = await node(o);
    expect(await http("GET", "/aligner/classifications", undefined, await n.headers())).toMatchObject({ status: 200 });
    expect(await http("GET", "/relay/classifications/version", undefined, await n.headers())).toEqual({ status: 200, json: { version: 0 } });
    expect((await http("POST", "/aligner/classifications/status", { version: 0, unmatched: [] }, await n.headers())).status).toBe(204);
    expect((await http("GET", "/aligner/classifications", undefined, { "X-Swarm-Org": n.orgId, "X-Swarm-Node": n.nodeId })).status).toBe(403);
  });
});

describe("the desktop app's spellings and the clearance map", () => {
  it("serves /aligner/nodes/* as /relay/nodes/*, and maps a person's access", async () => {
    const o = await owner();
    await node(o);
    expect((await http("PUT", "/aligner/nodes/laptop/access", { scope: "company", min_clearance: "C" }, await as(o.token))).json)
      .toEqual({ node_name: "laptop", scope: "company", min_clearance: "C" });
    const map = await http("GET", `/aligner/users/${encodeURIComponent(o.email)}/clearance-map`, undefined, await as(o.token));
    expect(map.json).toEqual({ email: o.email, nodes: [{ node_name: "laptop", clearance: "ZZ", scope: "company" }], denied: [] });
  });
});
