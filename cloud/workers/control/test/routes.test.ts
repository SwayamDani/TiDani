// P7 cutover: control serves the whole API (cloud/api/openapi.json) behind the gateway. Every
// operation has a handler here, but the two the gateway answers itself; a caller in no
// workspace gets the server's answer, route by route; and an admin write needs a token from
// the account's current epoch (RFC 0001 §9.1).

import { env, exports } from "cloudflare:workers";
import { describe, expect, it } from "vitest";
import spec from "../../../api/openapi.json";
import { UNROUTED } from "../src/unrouted.ts";
import { account } from "./helpers.ts";

/** Answered by the gateway, never handed to control. */
const AT_THE_EDGE = new Set(["GET /.well-known/swarm-grant-keys", "POST /relay/transcribe"]);
const METHODS = ["get", "post", "put", "patch", "delete"];

const operations = Object.entries(spec.paths as Record<string, Record<string, unknown>>).flatMap(([template, item]) =>
  Object.keys(item).filter((m) => METHODS.includes(m)).map((m) => ({ method: m.toUpperCase(), template })));

const call = (method: string, path: string, headers: Record<string, string> = {}, body?: unknown) =>
  exports.default.fetch(`https://control.internal${path}`, {
    method, redirect: "manual", headers: { "Content-Type": "application/json", ...headers }, ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });

describe("the API snapshot", () => {
  it.each(operations.filter((o) => !AT_THE_EDGE.has(`${o.method} ${o.template}`)))("$method $template has a handler", async ({ method, template }) => {
    const path = template.replace(/\{[^}]+\}/g, crypto.randomUUID());
    const response = await call(method, path, {}, method === "GET" || method === "DELETE" ? undefined : {});
    expect(response.headers.get(UNROUTED)).toBeNull();
    await response.body?.cancel();
  });

  it("marks a path no handler serves", async () => {
    const response = await call("GET", "/server/only");
    expect(response.status).toBe(404);
    expect(response.headers.get(UNROUTED)).toBe("1");
  });

  it("publishes the access tokens' keys from PlatformDO", async () => {
    const keys = await (await call("GET", "/.well-known/swarm-auth-keys")).json<{ keys: { kid: string }[] }>();
    expect(keys.keys.length).toBeGreaterThan(0);
    expect(keys.keys[0]?.kid).toMatch(/^ak-/);
  });
});

describe("a caller in no workspace", () => {
  const as = (userId: string) => ({ "X-Swarm-User": userId, "X-Swarm-Email": "x@x.test", "X-Swarm-Epoch": "0" });

  it("is answered as the server answered, route by route", async () => {
    const userId = crypto.randomUUID();
    await account(userId);
    const answer = async (method: string, path: string) => {
      const r = await call(method, path, as(userId), method === "GET" ? undefined : {});
      return { status: r.status, body: await r.json() };
    };
    const none = (detail: string) => ({ status: 404, body: { detail } });
    expect(await answer("GET", "/relay/logs")).toEqual({ status: 200, body: [] });
    expect(await answer("GET", "/relay/nodes")).toEqual(none("No orchestrator registered"));
    expect(await answer("GET", "/relay/workspace-users")).toEqual(none("No orchestrator registered for this account"));
    expect(await answer("GET", "/relay/users/pending-deletions")).toEqual(none("No orchestrator registered for this account"));
    expect(await answer("GET", `/relay/teams/${crypto.randomUUID()}`)).toEqual(none("Team not found"));
    expect(await answer("GET", "/relay/teams/tree")).toEqual(none("No workspace for this account"));
    expect(await answer("GET", "/relay/company")).toEqual(none("No workspace for this account"));
  });

  it("is told to sign in when the gateway named nobody", async () => {
    const r = await call("GET", "/relay/teams");
    expect(r.status).toBe(401);
    expect(await r.json()).toEqual({ detail: "Authorization header missing" });
  });
});

describe("an admin write", () => {
  it("is refused for a token from before the account's epoch moved, and a read is not", async () => {
    const userId = crypto.randomUUID();
    await account(userId);
    const orgId = crypto.randomUUID();
    const org = env.ORG.getByName(`org:${orgId}`);
    await org.create(orgId, { name: "Acme", ownerUserId: userId });
    await org.people(orgId, { userId, email: "x@x.test" }, { op: "add", person: { userId, email: "x@x.test", role: "admin", clearance: "Z", activated: true } });
    await env.ACCOUNT.getByName(`acct:${userId}`).setPassword(userId, "a new password");
    const stale = { "X-Swarm-User": userId, "X-Swarm-Email": "x@x.test", "X-Swarm-Org": orgId, "X-Swarm-Epoch": "0" };

    const write = await call("POST", "/relay/teams", stale, { name: "Sales" });
    expect(write.status).toBe(401);
    expect(await write.json()).toEqual({ detail: "Token has been revoked" });
    const invite = await call("POST", "/relay/workspace-users/add", stale, { email: "new@x.test" });
    expect(invite.status).toBe(401);
    expect((await call("GET", "/relay/teams", stale)).status).toBe(200);
    expect((await call("POST", "/relay/teams", { ...stale, "X-Swarm-Epoch": "1" }, { name: "Sales" })).status).toBe(200);
  });
});

describe("a question socket", () => {
  const socket = (headers: Record<string, string>) =>
    exports.default.fetch("https://control.internal/relay/ws", { headers: { Upgrade: "websocket", ...headers } });

  /** A refused socket is opened, then closed at once: its code and reason say why. */
  const closeOf = async (response: Response) => {
    const ws = response.webSocket;
    if (ws === null) throw new Error(`not upgraded: ${String(response.status)}`);
    const closed = new Promise<[number, string]>((resolve) => {
      ws.addEventListener("close", (e) => { resolve([e.code, e.reason]); });
    });
    ws.accept();
    return closed;
  };

  it("says why it is refused: no caller (4001), no workspace (4004), a token from an older epoch (4003)", async () => {
    const userId = crypto.randomUUID();
    await account(userId);
    expect(await closeOf(await socket({}))).toEqual([4001, "Missing token"]);
    expect(await closeOf(await socket({ "X-Swarm-User": userId, "X-Swarm-Epoch": "0" }))).toEqual([4004, "No workspace for this account"]);
    await env.ACCOUNT.getByName(`acct:${userId}`).setPassword(userId, "a new password");
    expect(await closeOf(await socket({ "X-Swarm-User": userId, "X-Swarm-Epoch": "0", "X-Swarm-Org": crypto.randomUUID() }))).toEqual([4003, "Token has been revoked"]);
  });

  it("leaves the history to a signed-in caller: 401 with none", async () => {
    const r = await call("GET", "/relay/history/conversations");
    expect(r.status).toBe(401);
    expect(await r.json()).toEqual({ detail: "Authorization header missing" });
  });
});
