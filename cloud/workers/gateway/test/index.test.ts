// The gateway in workerd: health, forwarding to control with the caller named, CORS, the
// sign-in protections, access tokens at the edge, and the public key sets.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { env } from "cloudflare:workers";
import worker from "../src/index.ts";
import { account, type Control, fakeControl, ORG, testEnv, USER, WEB } from "./helpers.ts";

let control: Control;
beforeEach(async () => {
  control = await fakeControl();
  await account();
});

afterEach(() => {
  vi.restoreAllMocks();
});

const call = (path: string, init: RequestInit = {}, overrides: Partial<Env> = {}) =>
  worker.fetch(new Request(`https://api.swarm.test${path}`, init), testEnv(control, overrides));

describe("health", () => {
  it("answers the health check itself", async () => {
    const r = await call("/healthz");
    expect(await r.json()).toEqual({ status: "ok" });
    expect(control.seen).toEqual([]);
  });
});

describe("forwarding to control", () => {
  it("hands a request on unchanged and returns control's answer", async () => {
    const r = await call("/auth/login?x=1", { method: "POST", headers: { "Content-Type": "application/json", Cookie: "c=1" }, body: '{"email":"a@b.test"}' });
    expect(r.headers.get("X-From-Control")).toBe("yes");
    const seen = control.seen[0];
    expect(seen?.method).toBe("POST");
    expect(`${seen?.url.pathname ?? ""}${seen?.url.search ?? ""}`).toBe("/auth/login?x=1");
    expect(seen?.body).toBe('{"email":"a@b.test"}');
    expect(seen?.headers.get("Cookie")).toBe("c=1");
  });

  it("names nobody without a token, and drops any X-Swarm-* header a client sends", async () => {
    await call("/relay/teams", { headers: { "X-Swarm-User": USER, "X-Swarm-Org": ORG, "x-swarm-node": "n" } });
    const headers = control.seen[0]?.headers;
    expect([...(headers?.keys() ?? [])].filter((k) => k.startsWith("x-swarm-"))).toEqual([]);
  });

  it("passes on which client this is, as web or desktop only", async () => {
    for (const [sent, passed] of [["web", "web"], ["desktop", "desktop"], ["admin", null], ["web, desktop", null]] as const) {
      control.seen.length = 0;
      await call("/auth/login", { method: "POST", headers: { "X-Swarm-Client": sent }, body: "{}" });
      expect(control.seen[0]?.headers.get("X-Swarm-Client") ?? null).toBe(passed);
    }
  });

  it("names the caller a valid token's account is, with the workspace the directory says they are in now", async () => {
    // The token's own org claim is stale: the directory's is the one that counts.
    const token = await control.token({ org: null });
    await call("/relay/teams", { headers: { Authorization: `Bearer ${token}`, "X-Swarm-Org": crypto.randomUUID() } });
    const headers = control.seen[0]?.headers;
    expect(headers?.get("X-Swarm-User")).toBe(USER);
    expect(headers?.get("X-Swarm-Email")).toBe("alice@example.com");
    expect(headers?.get("X-Swarm-Epoch")).toBe("0");
    expect(headers?.get("X-Swarm-Org")).toBe(ORG);
    expect(headers?.get("Authorization")).toBe(`Bearer ${token}`);
  });

  it("names no workspace for an account in none, or in one that is suspended", async () => {
    const other = crypto.randomUUID();
    await account(other, null);
    await call("/auth/me", { headers: { Authorization: `Bearer ${await control.token({ sub: other })}` } });
    expect(control.seen[0]?.headers.get("X-Swarm-Org")).toBeNull();
    const suspended = crypto.randomUUID();
    await account(suspended, crypto.randomUUID(), "active", "suspended");
    await call("/auth/me", { headers: { Authorization: `Bearer ${await control.token({ sub: suspended })}` } });
    expect(control.seen[1]?.headers.get("X-Swarm-Org")).toBeNull();
  });

  it("refuses a valid token whose account is deleted, or the directory doesn't know", async () => {
    const deleted = crypto.randomUUID();
    await account(deleted, ORG, "deleted_grace");
    expect(await (await call("/relay/teams", { headers: { Authorization: `Bearer ${await control.token({ sub: deleted })}` } })).json())
      .toEqual({ detail: "Account has been deleted" });
    expect((await call("/relay/teams", { headers: { Authorization: `Bearer ${await control.token({ sub: crypto.randomUUID() })}` } })).status).toBe(401);
    expect(control.seen).toEqual([]);
  });

  it("forwards the client's address as Cloudflare saw it, never as the client claims it", async () => {
    await call("/auth/login", { method: "POST", headers: { "CF-Connecting-IP": "198.51.100.7", "X-Forwarded-For": "10.0.0.1" }, body: "{}" });
    expect(control.seen[0]?.headers.get("X-Forwarded-For")).toBe("198.51.100.7");
  });

  it("returns redirects to the client instead of following them", async () => {
    control.respond = () => new Response(null, { status: 302, headers: { Location: "https://accounts.google.com/o/oauth2/v2/auth" } });
    const r = await call("/auth/google");
    expect(r.status).toBe(302);
    expect(r.headers.get("Location")).toBe("https://accounts.google.com/o/oauth2/v2/auth");
  });

  it("sends a GET that came with a body on without it", async () => {
    await call("/relay/company", { method: "GET", headers: { "Content-Type": "application/json", "Content-Length": "2" } });
    expect(control.seen[0]?.body).toBe("");
  });

  it("answers 502 when control can't be reached", async () => {
    control.respond = () => { throw new Error("gone"); };
    const r = await call("/auth/login", { method: "POST", body: "{}" });
    expect(r.status).toBe(502);
    expect(await r.json()).toEqual({ detail: "Service unavailable" });
  });

  it("keeps the server's /internal/* closed", async () => {
    expect((await call("/internal/migrate/x/export")).status).toBe(404);
    expect(control.seen).toEqual([]);
  });
});

describe("CORS", () => {
  it("answers a preflight from an allowed origin itself, and refuses any other", async () => {
    const ok = await call("/auth/login", { method: "OPTIONS", headers: { Origin: WEB, "Access-Control-Request-Method": "POST" } });
    expect(ok.status).toBe(200);
    expect(ok.headers.get("Access-Control-Allow-Origin")).toBe(WEB);
    const no = await call("/auth/login", { method: "OPTIONS", headers: { Origin: "https://evil.test", "Access-Control-Request-Method": "POST" } });
    expect(no.status).toBe(400);
    expect(control.seen).toEqual([]);
  });

  it("sets its own CORS headers in place of control's", async () => {
    control.respond = () => new Response("{}", { headers: { "Access-Control-Allow-Origin": "*" } });
    const r = await call("/relay/company", { headers: { Origin: WEB } });
    expect(r.headers.get("Access-Control-Allow-Origin")).toBe(WEB);
  });
});

describe("abuse controls", () => {
  it("limits each address on the sign-in and guessable endpoints, as the server's limiter answered", async () => {
    for (const path of ["/auth/login", "/auth/set-password", "/billing/checkout"]) {
      const statuses: number[] = [];
      for (let i = 0; i < 12; i++) statuses.push((await call(path, { method: "POST", headers: { "CF-Connecting-IP": `203.0.113.${String(path.length)}` }, body: "{}" })).status);
      expect(statuses.filter((s) => s === 429).length, path).toBeGreaterThan(0);
    }
  });

  it("does not limit other endpoints", async () => {
    for (let i = 0; i < 12; i++) expect((await call("/relay/company", { headers: { "CF-Connecting-IP": "203.0.113.99" } })).status).toBe(200);
  });

  it("enforces Turnstile on the sign-in pages only, when told to", async () => {
    const on = { TURNSTILE_MODE: "enforce", TURNSTILE_SECRET: "s" } as Partial<Env>;
    expect((await call("/auth/register", { method: "POST", headers: { "CF-Connecting-IP": "203.0.113.50" }, body: "{}" }, on)).status).toBe(403);
    expect((await call("/auth/register", { method: "POST", headers: { "CF-Connecting-IP": "203.0.113.51", "CF-Turnstile-Response": "human" }, body: "{}" }, on)).status).toBe(200);
    // accept-invite is limited, but its page renders no widget: no Turnstile there.
    expect((await call("/auth/accept-invite", { method: "POST", headers: { "CF-Connecting-IP": "203.0.113.52" }, body: "{}" }, on)).status).toBe(200);
  });
});

describe("access tokens at the edge", () => {
  it("refuses a bad token with the server's own answer, and never bothers control", async () => {
    const bad = `${await control.token()}x`;
    const r = await call("/relay/teams", { headers: { Authorization: `Bearer ${bad}` } });
    expect(r.status).toBe(401);
    expect(await r.json()).toEqual({ detail: "Invalid or malformed token" });
    const expired = await control.token({ exp: Math.floor(Date.now() / 1000) - 120 });
    expect(await (await call("/relay/teams", { headers: { Authorization: `Bearer ${expired}` } })).json()).toEqual({ detail: "Token expired" });
    expect(control.seen).toEqual([]);
  });

  it("refuses an HS256 token from before P2: nothing verifies one any more", async () => {
    const legacy = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ4In0.AAAA";
    expect((await call("/relay/teams", { headers: { Authorization: `Bearer ${legacy}` } })).status).toBe(401);
  });

  it("ignores a token sent to an endpoint that doesn't read one", async () => {
    await call("/auth/login", { method: "POST", headers: { Authorization: "Bearer garbage" }, body: "{}" });
    expect(control.seen).toHaveLength(1);
    expect(control.seen[0]?.headers.get("X-Swarm-User")).toBeNull();
  });

  it("picks up a key staged after it last looked, once per few seconds at most", async () => {
    await call("/relay/teams", { headers: { Authorization: `Bearer ${await control.token()}` } });
    const staged = await control.stage("ak-next");
    const { sign, claims } = await import("./helpers.ts");
    const token = await sign(staged, claims());
    // Within a few seconds of the last look, an unknown kid is refused without asking again.
    expect((await call("/relay/teams", { headers: { Authorization: `Bearer ${token}` } })).status).toBe(401);
    expect(control.keyFetches).toBe(1);
    const now = Date.now();
    vi.spyOn(Date, "now").mockReturnValue(now + 6_000);
    expect((await call("/relay/teams", { headers: { Authorization: `Bearer ${token}` } })).status).toBe(200);
    expect(control.keyFetches).toBe(2);
  });

  it("checks the token a Drive link carries in its query string", async () => {
    await call(`/connectors/gdrive/oauth/start?token=${await control.token()}`);
    expect(control.seen[0]?.headers.get("X-Swarm-User")).toBe(USER);
    expect((await call("/connectors/gdrive/oauth/start?token=garbage")).status).toBe(401);
  });

  it("closes a browser's socket with 4003 and the reason for a bad token, and names the caller and the token's expiry on a good one", async () => {
    const ws = (token: string, path = "/relay/ws") => call(path, { headers: { Upgrade: "websocket", "Sec-WebSocket-Protocol": token } });
    for (const path of ["/relay/ws", "/relay/nodes/laptop/logs"]) {
      const refused = await ws("garbage", path);
      expect(refused.status).toBe(101);
      // Named back, or the browser fails the handshake before it can read the close.
      expect(refused.headers.get("Sec-WebSocket-Protocol")).toBe("garbage");
      const socket = refused.webSocket;
      if (socket === null) throw new Error("not upgraded");
      const closed = new Promise<[number, string]>((resolve) => {
        socket.addEventListener("close", (e) => { resolve([e.code, e.reason]); });
      });
      socket.accept();
      const [code, reason] = await closed;
      expect(code).toBe(4003);
      expect(reason).not.toBe("");
    }
    expect(control.seen).toEqual([]);
    control.respond = () => new Response("ok");
    const token = await control.token();
    await ws(token);
    const headers = control.seen[0]?.headers;
    expect(headers?.get("X-Swarm-User")).toBe(USER);
    expect(Number(headers?.get("X-Swarm-Token-Exp"))).toBeGreaterThan(Date.now() / 1000);
  });
});

describe("the public key sets", () => {
  it("publishes the access tokens' keys from control, cacheable", async () => {
    const r = await call("/.well-known/swarm-auth-keys");
    expect(r.headers.get("Cache-Control")).toBe("public, max-age=300");
    expect((await r.json<{ keys: unknown[] }>()).keys).toHaveLength(1);
  });

  it("publishes the retired platform grant set empty", async () => {
    expect(await (await call("/.well-known/swarm-grant-keys")).json()).toEqual({ keys: [] });
    expect(control.seen).toEqual([]);
  });

  it("asks control for an org's grant keys only for an org the directory has", async () => {
    expect((await call(`/.well-known/swarm-grant-keys/${crypto.randomUUID()}`)).status).toBe(404);
    expect(control.seen).toEqual([]);
    control.respond = () => Response.json({ keys: [{ kid: "gk-1" }] });
    const r = await call(`/.well-known/swarm-grant-keys/${ORG}`);
    expect(await r.json()).toEqual({ keys: [{ kid: "gk-1" }] });
    expect(r.headers.get("Cache-Control")).toBe("public, max-age=60");
  });
});

describe("a voice prompt", () => {
  it("is refused without a workspace, and 503 without a speech-to-text server", async () => {
    const lonely = crypto.randomUUID();
    await account(lonely, null);
    const post = async (sub: string) => call("/relay/transcribe", { method: "POST", headers: { Authorization: `Bearer ${await control.token({ sub })}` }, body: new FormData() });
    expect((await post(lonely)).status).toBe(404);
    expect((await post(USER)).status).toBe(503);
    expect(env.STT_URL).toBe("");
  });
});
