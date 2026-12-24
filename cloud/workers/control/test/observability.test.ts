// P7: what the server served about a workspace's activity: the metrics summary (people by
// email), the activity log, and an admin's live tail of a node's log.

import { CONNECT_AUDIENCE, CONNECT_TYPE, encodePublicKey, keysFromJwks, toBase64Url, verifyAccessToken } from "@swarm/crypto";
import { env, exports } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { accountById } from "../src/directory.ts";
import type { Mail } from "../src/mail.ts";
import { PLATFORM_NAME } from "../src/platform.ts";
import { forgetSigner } from "../src/tokens.ts";
import { until } from "./helpers.ts";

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

async function http(method: string, path: string, body?: unknown, headers: Record<string, string> = {}): Promise<{ status: number; json: unknown }> {
  const init: RequestInit = { method, headers: { "Content-Type": "application/json", ...headers } };
  if (body !== undefined) init.body = JSON.stringify(body);
  const r = await exports.default.fetch(`https://control.internal${path}`, init);
  const text = await r.text();
  return { status: r.status, json: text === "" ? null : JSON.parse(text) as unknown };
}

async function as(token: unknown): Promise<Record<string, string>> {
  const jwks = await env.PLATFORM.getByName(PLATFORM_NAME).jwks();
  const c = await verifyAccessToken(String(token), { keys: await keysFromJwks(jwks), issuer: env.AUTH_ISSUER });
  const row = await accountById(env.DIRECTORY, c.sub);
  return { "X-Swarm-User": c.sub, "X-Swarm-Org": row?.org_id ?? "", "X-Swarm-Email": c.email, "X-Swarm-Epoch": String(c.epoch) };
}

async function workspace() {
  const email = fresh("owner");
  const checkout = (await http("POST", "/billing/checkout", { email, password: "correct horse", plan: "starter" })).json as Json;
  const confirm = (await http("POST", "/billing/confirm", { subscription_id: checkout["subscription_id"], company_name: "Acme" }, await as(checkout["token"]))).json as Json;
  const headers = await as(confirm["token"]);
  return { email, token: confirm["token"], headers, orgId: headers["X-Swarm-Org"] ?? "", userId: headers["X-Swarm-User"] ?? "" };
}

async function member(o: Awaited<ReturnType<typeof workspace>>) {
  const email = fresh("member");
  await http("POST", "/relay/workspace-users/add", { email }, o.headers);
  const invite = mails.find((m) => m.kind === "invite" && m.to === email);
  if (invite?.kind !== "invite") throw new Error("no invite");
  const accepted = (await http("POST", "/auth/accept-invite", { token: new URL(invite.joinUrl).searchParams.get("token"), password: "correct horse" })).json as Json;
  const headers = await as(accepted["token"]);
  return { email, headers, userId: headers["X-Swarm-User"] ?? "" };
}

const event = (userId: string, outcome: string, ts = Date.now()) => ({
  session_id: crypto.randomUUID(), user_id: userId, ts, outcome, intent: "lookup", node_ids: [crypto.randomUUID()], duration_ms: 1_000,
  error_code: outcome === "error" ? "llm_unavailable" : null, verticals: ["text"], chunks_returned: 3,
});

describe("the metrics summary", () => {
  it("counts by person, named by email, with the latest events", async () => {
    const o = await workspace();
    const m = await member(o);
    await env.ORG.getByName(`org:${o.orgId}`).rollup(o.orgId, [event(o.userId, "ok"), event(o.userId, "error"), event(m.userId, "no_results"), event(crypto.randomUUID(), "ok")]);
    const summary = (await http("GET", "/relay/metrics", undefined, o.headers)).json as Json;
    expect(summary).toMatchObject({ total_queries: 4, successful: 3, failed: 1, avg_duration_ms: 1_000 });
    expect(summary["per_user"]).toEqual({
      [o.email]: { total: 2, successful: 1, failed: 1 },
      [m.email]: { total: 1, successful: 1, failed: 0 },
      "deleted account": { total: 1, successful: 1, failed: 0 },
    });
    const recent = summary["recent"] as Json[];
    expect(recent).toHaveLength(4);
    expect(recent[0]).toMatchObject({ intent: "lookup", verticals: ["text"], nodes_queried: 1, chunks_returned: 3 });
    expect(recent.find((r) => r["outcome"] === "error")).toMatchObject({ subject: o.email, error_code: "llm_unavailable", successful: false });
    // An admin's only.
    expect((await http("GET", "/relay/metrics", undefined, m.headers)).status).toBe(403);
  });
});

describe("the activity log", () => {
  it("lists the audit feed newest first, searchable, and recent questions for admins only", async () => {
    const o = await workspace();
    const m = await member(o);
    await env.ORG.getByName(`org:${o.orgId}`).rollup(o.orgId, [event(m.userId, "ok")]);
    const all = (await http("GET", "/relay/logs", undefined, o.headers)).json as Json[];
    expect(all.map((e) => e["action"])).toEqual(expect.arrayContaining(["workspace_user_added", "query"]));
    expect(all.find((e) => e["action"] === "query")).toMatchObject({ category: "query", detail: `${m.email} asked: lookup (ok)`, actor: m.email });
    const times = all.map((e) => String(e["created_at"]));
    expect([...times].sort().reverse()).toEqual(times);
    const found = (await http("GET", `/relay/logs?category=security&search=${encodeURIComponent(m.email.toUpperCase())}`, undefined, o.headers)).json as Json[];
    expect(found.map((e) => e["action"])).toEqual(["workspace_user_added"]);
    const theirs = (await http("GET", "/relay/logs", undefined, m.headers)).json as Json[];
    expect(theirs.some((e) => e["category"] === "query")).toBe(false);
    expect(((await http("GET", "/relay/logs?limit=1", undefined, o.headers)).json as Json[])).toHaveLength(1);
    expect((await http("GET", "/relay/logs?limit=0", undefined, o.headers)).status).toBe(422);
    expect((await http("GET", "/relay/logs?limit=501", undefined, o.headers)).status).toBe(422);
  });
});

describe("a node's log, live", () => {
  async function connectedNode(o: Awaited<ReturnType<typeof workspace>>) {
    const pair = (await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"])) as CryptoKeyPair;
    const publicKey = encodePublicKey(new Uint8Array((await crypto.subtle.exportKey("raw", pair.publicKey)) as ArrayBuffer));
    const reg = (await http("POST", "/aligner/register", { node_name: "laptop", device_public_key: publicKey }, o.headers)).json as Json;
    const nodeId = String(reg["node_id"]);
    const now = Math.floor(Date.now() / 1000);
    const h = toBase64Url(utf8(JSON.stringify({ alg: "EdDSA", typ: CONNECT_TYPE })));
    const p = toBase64Url(utf8(JSON.stringify({ aud: CONNECT_AUDIENCE, sub: nodeId, org: o.orgId, jti: crypto.randomUUID().replace(/-/g, ""), iat: now, exp: now + 60 })));
    const token = `${h}.${p}.${toBase64Url(new Uint8Array(await crypto.subtle.sign("Ed25519", pair.privateKey, utf8(`${h}.${p}`))))}`;
    const response = await exports.default.fetch("https://control.internal/relay/aligner", {
      headers: { Upgrade: "websocket", "Sec-WebSocket-Protocol": token, "X-Swarm-Org": o.orgId, "X-Swarm-Node": nodeId },
    });
    const ws = response.webSocket;
    if (ws === null) throw new Error(`node not connected: ${String(response.status)}`);
    const received: Json[] = [];
    ws.accept();
    ws.addEventListener("message", (e) => received.push(JSON.parse(e.data as string) as Json));
    return { ws, received };
  }

  async function watch(headers: Record<string, string>) {
    const response = await exports.default.fetch("https://control.internal/relay/nodes/laptop/logs", {
      headers: { Upgrade: "websocket", "Sec-WebSocket-Protocol": "access-token", ...headers },
    });
    const ws = response.webSocket;
    if (ws === null) throw new Error(`not upgraded: ${String(response.status)}`);
    const got = { ws, frames: [] as Json[], closed: null as { code: number; reason: string } | null, protocol: response.headers.get("Sec-WebSocket-Protocol") };
    ws.accept();
    ws.addEventListener("message", (e) => got.frames.push(JSON.parse(e.data as string) as Json));
    ws.addEventListener("close", (e) => (got.closed = { code: e.code, reason: e.reason }));
    return got;
  }

  it("starts the node streaming for the first watcher, fans its lines out, and stops it when the last leaves", async () => {
    const o = await workspace();
    const node = await connectedNode(o);
    const watcher = await watch(o.headers);
    expect(watcher.protocol).toBe("access-token");
    await until(() => node.received.some((f) => f["type"] === "watch_start"));
    node.ws.send(JSON.stringify({ type: "log_line", line: "indexing report.pdf" }));
    await until(() => watcher.frames.length > 0);
    expect(watcher.frames[0]).toEqual({ type: "log_line", line: "indexing report.pdf" });
    watcher.ws.close(1000, "done");
    await until(() => node.received.some((f) => f["type"] === "watch_stop"));
  });

  it("tells a watcher the node is offline, and refuses someone with no authority over it", async () => {
    const o = await workspace();
    await http("POST", "/aligner/register", { node_name: "laptop" }, o.headers);
    const offline = await watch(o.headers);
    await until(() => offline.frames.length > 0);
    expect(offline.frames[0]).toMatchObject({ type: "error", code: "node_offline" });
    // Refused with a close code and the reason, which a browser can read (a 403 it can't).
    const m = await member(o);
    const refused = await watch(m.headers);
    await until(() => refused.closed !== null);
    expect(refused.closed?.code).toBe(4003);
    expect(refused.closed?.reason).not.toBe("");
    expect(refused.frames).toEqual([]);
  });
});
