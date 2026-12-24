// P7.3: Google sign-in, HandoffDO, and the desktop app's poll.

import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import { STATE_COOKIE } from "../src/accounts/oauth.ts";
import { accountByIndex, emailIndex } from "../src/directory.ts";
import { type HandoffDO, sha256Hex } from "../src/handoff.ts";
import { forgetSigner } from "../src/tokens.ts";

afterEach(() => {
  vi.restoreAllMocks();
  forgetSigner();
});

const b64url = (text: string) => btoa(text).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
const idToken = (claims: Record<string, unknown>) => `${b64url('{"alg":"RS256"}')}.${b64url(JSON.stringify(claims))}.sig`;

interface Provider { idClaims?: Record<string, unknown>; graph?: Record<string, unknown>; tokenStatus?: number }

/** The providers' token endpoint (and Graph), answering with an ID token for the nonce it was sent off with. */
function providers(p: Provider, seen: { token: URLSearchParams[] } = { token: [] }) {
  vi.spyOn(globalThis, "fetch").mockImplementation((input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input instanceof Request ? input.url : input);
    if (url === "https://oauth2.googleapis.com/token") {
      seen.token.push(init?.body instanceof URLSearchParams ? init.body : new URLSearchParams());
      if (p.tokenStatus !== undefined) return Promise.resolve(new Response("{}", { status: p.tokenStatus }));
      return Promise.resolve(Response.json({ id_token: idToken(p.idClaims ?? {}), access_token: "graph-token" }));
    }
    throw new Error(`unexpected fetch ${url}`);
  });
  return seen;
}

async function get(path: string, headers: Record<string, string> = {}): Promise<Response> {
  return exports.default.fetch(`https://control.internal${path}`, { headers, redirect: "manual" });
}

/** Off to the provider: the state, the nonce and the cookie the browser gets. */
async function start(provider: "google", query = "") {
  const r = await get(`/auth/${provider}${query}`);
  expect(r.status).toBe(302);
  const to = new URL(r.headers.get("Location") ?? "");
  const cookie = (r.headers.get("Set-Cookie") ?? "").split(";")[0] ?? "";
  return { to, state: to.searchParams.get("state") ?? "", nonce: to.searchParams.get("nonce") ?? "", cookie };
}

/** WEB_BASE_URL in the tests' environment (wrangler.jsonc). */
const WEBSITE = "http://127.0.0.1:3000";

/** The refresh cookie a response sets, as a browser would send it back. */
function refreshCookieOf(r: Response): string {
  const set = r.headers.getSetCookie().find((c) => c.startsWith("__Secure-swarm_refresh="));
  return set?.split(";")[0] ?? "";
}

const google = (nonce: string, email: string, extra: Record<string, unknown> = {}) => ({
  iss: "https://accounts.google.com", aud: "google-client", nonce, exp: Math.floor(Date.now() / 1000) + 300,
  sub: "g-123", email, email_verified: true, name: "Ada Lovelace", ...extra,
});

describe("the redirect", () => {
  it("sends the browser to Google with a state, nonce and S256 challenge, and binds the state by cookie", async () => {
    const { to, state, cookie } = await start("google");
    expect(to.origin + to.pathname).toBe("https://accounts.google.com/o/oauth2/v2/auth");
    expect(to.searchParams.get("client_id")).toBe("google-client");
    expect(to.searchParams.get("redirect_uri")).toBe("https://api.test/auth/google/callback");
    expect(to.searchParams.get("code_challenge_method")).toBe("S256");
    expect(cookie).toBe(`${STATE_COOKIE}=${state}`);
  });

  it("refuses malformed desktop parameters", async () => {
    expect((await get("/auth/google?session_id=nope")).status).toBe(422);
    expect((await get(`/auth/google?session_id=${crypto.randomUUID()}&verifier_hash=XYZ`)).status).toBe(422);
  });
});

describe("a browser sign-in", () => {
  it("creates the account on first sign-in, links it after, and sends the browser to the website with its session in the cookie", async () => {
    const email = `g-${crypto.randomUUID().slice(0, 8)}@example.com`;
    const s = await start("google");
    const seen = providers({ idClaims: google(s.nonce, email) });
    const r = await get(`/auth/google/callback?state=${s.state}&code=abc`, { Cookie: s.cookie });
    expect(r.status).toBe(302);
    expect(r.headers.get("Location")).toBe(`${WEBSITE}/signed-in`);
    // The refresh token in an HttpOnly cookie for /auth only; nothing in the URL.
    const session = refreshCookieOf(r);
    expect(session).toMatch(/^__Secure-swarm_refresh=rt2\./);
    expect(r.headers.get("Set-Cookie")).toContain("HttpOnly; Secure; SameSite=Strict");
    // The website spends it for its first access token.
    const refreshed = await exports.default.fetch("https://control.internal/auth/refresh", {
      method: "POST", headers: { "X-Swarm-Client": "web", Origin: WEBSITE, Cookie: session },
    });
    expect(refreshed.status).toBe(200);
    expect(await refreshed.json<Record<string, unknown>>()).toMatchObject({ subject: email });
    // The code went with the PKCE verifier.
    expect(seen.token[0]?.get("code_verifier")).toMatch(/^[A-Za-z0-9_-]{43}$/);
    const row = await accountByIndex(env.DIRECTORY, await emailIndex(env, email));
    const profile = await env.ACCOUNT.getByName(`acct:${row?.user_id ?? ""}`).profile(row?.user_id ?? "");
    expect(profile).toMatchObject({ email, name: "Ada Lovelace", provider: "google", hasPassword: false });

    // Signing in again finds the same account.
    const again = await start("google");
    vi.restoreAllMocks();
    providers({ idClaims: google(again.nonce, email) });
    const second = await get(`/auth/google/callback?state=${again.state}&code=def`, { Cookie: again.cookie });
    expect(second.status).toBe(302);
    expect((await accountByIndex(env.DIRECTORY, await emailIndex(env, email)))?.user_id).toBe(row?.user_id);
  });

  it("links a password account with the same email", async () => {
    const email = `p-${crypto.randomUUID().slice(0, 8)}@example.com`;
    await exports.default.fetch("https://control.internal/auth/register", { method: "POST", body: JSON.stringify({ email, password: "correct horse" }) });
    const s = await start("google");
    providers({ idClaims: google(s.nonce, email.toUpperCase()) });
    expect((await get(`/auth/google/callback?state=${s.state}&code=abc`, { Cookie: s.cookie })).headers.get("Location")).toBe(`${WEBSITE}/signed-in`);
    const row = await accountByIndex(env.DIRECTORY, await emailIndex(env, email));
    const profile = await env.ACCOUNT.getByName(`acct:${row?.user_id ?? ""}`).profile(row?.user_id ?? "");
    expect(profile).toMatchObject({ provider: "google", hasPassword: true });
  });

  it("refuses a callback from another browser, a replay, a wrong nonce, and an unverified email, back to sign-in with a code", async () => {
    const email = `x-${crypto.randomUUID().slice(0, 8)}@example.com`;
    const s = await start("google");
    providers({ idClaims: google(s.nonce, email) });
    // Opened with no sign-in at all: a 400, as before.
    const bare = await get(`/auth/google/callback?state=${s.state}&code=abc`);
    expect(bare.status).toBe(400);
    expect(await bare.json()).toEqual({ detail: "The sign-in was cancelled or has expired. Start it again." });
    const signIn = (error: string) => `${WEBSITE}/sign-in?error=${error}`;
    expect((await get(`/auth/google/callback?state=${s.state}&code=abc`, { Cookie: `${STATE_COOKIE}=other` })).headers.get("Location")).toBe(signIn("cancelled"));
    expect((await get(`/auth/google/callback?state=${s.state}&code=abc`, { Cookie: s.cookie })).headers.get("Location")).toBe(`${WEBSITE}/signed-in`);
    const replay = await get(`/auth/google/callback?state=${s.state}&code=abc`, { Cookie: s.cookie });
    expect(replay.headers.get("Location")).toBe(signIn("cancelled"));
    expect(replay.headers.get("Set-Cookie")).not.toContain("swarm_refresh=rt2");

    const n = await start("google");
    vi.restoreAllMocks();
    providers({ idClaims: google("not-the-nonce", email) });
    expect((await get(`/auth/google/callback?state=${n.state}&code=abc`, { Cookie: n.cookie })).headers.get("Location")).toBe(signIn("cancelled"));

    const u = await start("google");
    vi.restoreAllMocks();
    providers({ idClaims: google(u.nonce, `u-${email}`, { email_verified: false }) });
    expect((await get(`/auth/google/callback?state=${u.state}&code=abc`, { Cookie: u.cookie })).headers.get("Location")).toBe(signIn("no_verified_email"));
  });

  it("sends a declined sign-in and an unreachable provider back to sign-in with their codes", async () => {
    const s = await start("google");
    const declined = await get(`/auth/google/callback?state=${s.state}&error=access_denied`, { Cookie: s.cookie });
    expect([declined.status, declined.headers.get("Location")]).toEqual([302, `${WEBSITE}/sign-in?error=cancelled`]);
    const t = await start("google");
    providers({ tokenStatus: 503 });
    expect((await get(`/auth/google/callback?state=${t.state}&code=abc`, { Cookie: t.cookie })).headers.get("Location")).toBe(`${WEBSITE}/sign-in?error=unavailable`);
  });
});

describe("a desktop sign-in", () => {
  it("hands the tokens over only with the verifier, and forgets them after five minutes", async () => {
    const sessionId = crypto.randomUUID();
    const verifier = "ab".repeat(32);
    const email = `d-${crypto.randomUUID().slice(0, 8)}@example.com`;
    const s = await start("google", `?session_id=${sessionId}&verifier_hash=${await sha256Hex(verifier)}`);
    const pending = await get(`/auth/oauth/status?session_id=${sessionId}&verifier=${verifier}`);
    expect(await pending.json()).toEqual({ token: null, refresh_token: null, account_restored: false, error: null });

    providers({ idClaims: google(s.nonce, email) });
    const page = await get(`/auth/google/callback?state=${s.state}&code=abc`, { Cookie: s.cookie });
    expect([page.status, page.headers.get("Location")]).toEqual([302, `${WEBSITE}/signed-in?app=desktop`]);
    // The desktop's tokens go by its poll, never to the browser.
    expect(page.headers.get("Set-Cookie")).not.toContain("swarm_refresh");

    expect((await get(`/auth/oauth/status?session_id=${sessionId}`)).status).toBe(403);
    expect((await get(`/auth/oauth/status?session_id=${sessionId}&verifier=${"cd".repeat(32)}`)).status).toBe(403);
    const done = await (await get(`/auth/oauth/status?session_id=${sessionId}&verifier=${verifier}`)).json<Record<string, unknown>>();
    expect(String(done["token"])).toMatch(/^ey/);
    expect(String(done["refresh_token"])).toMatch(/^rt2\./);

    const stub = env.HANDOFF.getByName(`handoff:${sessionId}`);
    await runInDurableObject(stub, (_i: HandoffDO, state) => {
      const row = state.storage.sql.exec<{ token_enc: string }>("SELECT token_enc FROM handoff").one();
      expect(row.token_enc).toMatch(/^v2:/);
    });
    expect(await runDurableObjectAlarm(stub)).toBe(true);
    expect(await (await get(`/auth/oauth/status?session_id=${sessionId}&verifier=${verifier}`)).json()).toMatchObject({ token: null, error: null });
  });

  it("records a refused sign-in for the app and shows the reason", async () => {
    const email = `r-${crypto.randomUUID().slice(0, 8)}@example.com`;
    // An account an administrator deleted: its owner can't restore it by signing in.
    const reg = await exports.default.fetch("https://control.internal/auth/register", { method: "POST", body: JSON.stringify({ email, password: "correct horse" }) });
    expect(reg.status).toBe(200);
    const row = await accountByIndex(env.DIRECTORY, await emailIndex(env, email));
    await env.ACCOUNT.getByName(`acct:${row?.user_id ?? ""}`).markDeleted(row?.user_id ?? "", { at: Date.now(), byUserId: crypto.randomUUID() });

    const sessionId = crypto.randomUUID();
    const s = await start("google", `?session_id=${sessionId}`);
    providers({ idClaims: google(s.nonce, email) });
    const page = await get(`/auth/google/callback?state=${s.state}&code=abc`, { Cookie: s.cookie });
    expect(page.headers.get("Location")).toBe(`${WEBSITE}/signed-in?app=desktop&error=deleted_by_admin`);
    expect(await (await get(`/auth/oauth/status?session_id=${sessionId}`)).json())
      .toEqual({ token: null, refresh_token: null, account_restored: false, error: "This account was deleted by a workspace administrator." });
  });
});
