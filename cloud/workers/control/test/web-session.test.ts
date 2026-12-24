// Phase 3 of the frontend revamp: the website's refresh token lives in an HttpOnly cookie,
// spent only from the website's own origin. Without X-Swarm-Client: web nothing changes.

import { keysFromJwks, verifyAccessToken } from "@swarm/crypto";
import { env, exports } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import { PLATFORM_NAME } from "../src/platform.ts";
import { forgetSigner } from "../src/tokens.ts";

afterEach(() => {
  vi.restoreAllMocks();
  forgetSigner();
});

/** WEB_BASE_URL in the tests' environment (wrangler.jsonc). */
const WEBSITE = "http://127.0.0.1:3000";
const WEB = { "X-Swarm-Client": "web", Origin: WEBSITE };
const fresh = () => `web-${crypto.randomUUID().slice(0, 8)}@example.com`;

async function post(path: string, body: unknown, headers: Record<string, string> = {}): Promise<Response> {
  return exports.default.fetch(`https://control.internal${path}`, {
    method: path === "/auth/account" ? "DELETE" : "POST",
    headers: { "Content-Type": "application/json", ...headers },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
}

/** The cookie as a browser would send it back, and the attributes it was set with. */
function sessionCookie(r: Response): { cookie: string; attributes: string } {
  const set = r.headers.getSetCookie().find((c) => c.startsWith("__Secure-swarm_refresh=")) ?? "";
  return { cookie: set.split(";")[0] ?? "", attributes: set.split(";").slice(1).map((a) => a.trim()).join("; ") };
}

/** The caller as the gateway names it, from a token it verified. */
async function as(token: unknown): Promise<Record<string, string>> {
  const c = await verifyAccessToken(String(token), { keys: await keysFromJwks(await env.PLATFORM.getByName(PLATFORM_NAME).jwks()), issuer: env.AUTH_ISSUER });
  return { "X-Swarm-User": c.sub, "X-Swarm-Org": c.org ?? "", "X-Swarm-Email": c.email, "X-Swarm-Epoch": String(c.epoch) };
}

describe("the website's session", () => {
  it("keeps the refresh token out of the body and in an HttpOnly cookie for /auth", async () => {
    const r = await post("/auth/register", { email: fresh(), password: "correct horse" }, WEB);
    expect(r.status).toBe(200);
    const body = await r.json<Record<string, unknown>>();
    expect(body).not.toHaveProperty("refresh_token");
    expect(String(body["token"])).toMatch(/^ey/);
    expect(r.headers.get("Cache-Control")).toBe("no-store");
    const { cookie, attributes } = sessionCookie(r);
    expect(cookie).toMatch(/^__Secure-swarm_refresh=rt2\./);
    expect(attributes).toBe("Max-Age=2592000; Path=/auth; HttpOnly; Secure; SameSite=Strict");
  });

  it("leaves every other client as it was", async () => {
    for (const headers of [{}, { "X-Swarm-Client": "desktop" }]) {
      const r = await post("/auth/register", { email: fresh(), password: "correct horse" }, headers);
      expect(String((await r.json<Record<string, unknown>>())["refresh_token"])).toMatch(/^rt2\./);
      expect(sessionCookie(r).cookie).toBe("");
    }
  });

  it("refreshes from the cookie, rotating it, only from the website's origin", async () => {
    const email = fresh();
    const reg = await post("/auth/register", { email, password: "correct horse" }, WEB);
    const first = sessionCookie(reg).cookie;

    for (const origin of [{}, { Origin: "https://evil.example" }]) {
      const refused = await post("/auth/refresh", undefined, { "X-Swarm-Client": "web", Cookie: first, ...origin });
      expect(refused.status).toBe(403);
    }

    const next = await post("/auth/refresh", undefined, { ...WEB, Cookie: first });
    expect(next.status).toBe(200);
    expect(await next.json<Record<string, unknown>>()).toMatchObject({ subject: email });
    const second = sessionCookie(next).cookie;
    expect(second).toMatch(/^__Secure-swarm_refresh=rt2\./);
    expect(second).not.toBe(first);

    // A cookie that is no refresh token is refused, and the browser told to drop it.
    const forged = await post("/auth/refresh", undefined, { ...WEB, Cookie: `${second}x` });
    expect(forged.status).toBe(401);
    expect(forged.headers.getSetCookie()).toContain("__Secure-swarm_refresh=; Max-Age=0; Path=/auth; HttpOnly; Secure; SameSite=Strict");
  });

  it("answers a website with no cookie as signed out, not as a malformed request", async () => {
    const none = await post("/auth/refresh", undefined, WEB);
    expect(none.status).toBe(401);
    expect(await none.json()).toEqual({ detail: "Not signed in" });
    // Without the website's header, the body is still where the token goes.
    expect((await post("/auth/refresh", undefined, {})).status).toBe(422);
  });

  it("logs in and sets a password into a cookie too", async () => {
    const email = fresh();
    await post("/auth/register", { email, password: "correct horse" });
    const login = await post("/auth/login", { email, password: "correct horse" }, WEB);
    expect(login.status).toBe(200);
    expect(await login.json()).not.toHaveProperty("refresh_token");
    expect(sessionCookie(login).cookie).not.toBe("");
    // A refusal sets nothing.
    const wrong = await post("/auth/login", { email, password: "wrong horse" }, WEB);
    expect([wrong.status, sessionCookie(wrong).cookie]).toEqual([401, ""]);
  });

  it("clears the cookie on sign-out, even for a stale token, and on deleting the account", async () => {
    const reg = await post("/auth/register", { email: fresh(), password: "correct horse" }, WEB);
    const { token } = await reg.json<{ token: string }>();
    const caller = await as(token);
    const out = await post("/auth/sign-out", undefined, { ...WEB, ...caller });
    expect(out.status).toBe(204);
    expect(out.headers.getSetCookie()).toContain("__Secure-swarm_refresh=; Max-Age=0; Path=/auth; HttpOnly; Secure; SameSite=Strict");
    const again = await post("/auth/sign-out", undefined, { ...WEB, ...caller });
    expect(again.status).toBe(401);
    expect(sessionCookie(again).cookie).toBe("__Secure-swarm_refresh=");

    const other = await post("/auth/register", { email: fresh(), password: "correct horse" }, WEB);
    const gone = await post("/auth/account", undefined, { ...WEB, ...await as((await other.json<{ token: string }>()).token) });
    expect(gone.status).toBe(204);
    expect(sessionCookie(gone).cookie).toBe("__Secure-swarm_refresh=");
  });
});
