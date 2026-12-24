// Google sign-in (implementation plan P7.3), the server's authorization-code
// flows (routers/auth.py) without Authlib: the redirect, the callback, and the desktop app's
// poll. Both flows end on the website (WEB_BASE_URL): its /signed-in page, or /sign-in with
// a short error code. The website's own sign-in gets its refresh cookie on the way. What Authlib kept in its session cookie (the state and nonce) is a HandoffDO named by
// the state, bound to the browser by a cookie holding the state; the desktop sign-in is a
// HandoffDO named by the app's session id.
//
// The ID token comes straight from the provider's token endpoint over TLS, so its signature
// need not be checked (OpenID Connect Core §3.1.3.7); its audience, issuer, nonce and expiry
// are. PKCE (S256) protects the code on its way back.

import { parsePersonName } from "@swarm/contracts";
import {
  type AccountRow, accountByIndex, emailIndex, indexAccount, type Jurisdiction, normalizeEmail,
} from "../directory.ts";
import type { HandoffDO } from "../handoff.ts";
import { Refusal, restoreOnLogin } from "../lifecycle.ts";
import { log } from "../log.ts";
import { issueAccess } from "../tokens.ts";
import { BETA_CLOSED, betaAllows } from "./beta.ts";
import { accountOf, nameChanged, noteActivated } from "./common.ts";
import { failureCode, refreshCookie, websiteUrl } from "./web-session.ts";

type Provider = "google";

interface ProviderSpec {
  readonly label: string;
  readonly authorize: string;
  readonly token: string;
  readonly scope: string;
  readonly issuer: (iss: string) => boolean;
}

const PROVIDERS: Readonly<Record<Provider, ProviderSpec>> = {
  google: {
    label: "Google",
    authorize: "https://accounts.google.com/o/oauth2/v2/auth",
    token: "https://oauth2.googleapis.com/token",
    scope: "openid email profile",
    issuer: (iss) => iss === "https://accounts.google.com" || iss === "accounts.google.com",
  },
};

export const STATE_COOKIE = "swarm_oauth_state";
const SESSION_ID = /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;
const HEX_256 = /^[0-9a-f]{64}$/;
const CANCELLED = "The sign-in was cancelled or has expired. Start it again.";
const UNREACHABLE = "The sign-in provider could not be reached. Try again.";
const NEW_ACCOUNT_JURISDICTION: Jurisdiction = "default";

const detail = (status: number, text: string): Response => Response.json({ detail: text }, { status });

/** The browser, back to the website. The state cookie has done its job. */
function toWebsite(env: Env, path: string, query: Readonly<Record<string, string>>, setCookie?: string): Response {
  const headers = new Headers({ Location: websiteUrl(env, path, query), "Cache-Control": "no-store" });
  headers.append("Set-Cookie", `${STATE_COOKIE}=; Path=/auth; Max-Age=0; HttpOnly; Secure; SameSite=Lax`);
  if (setCookie !== undefined) headers.append("Set-Cookie", setCookie);
  return new Response(null, { status: 302, headers });
}

const handoff = (env: Env, name: string): DurableObjectStub<HandoffDO> => env.HANDOFF.getByName(name);

function credentials(env: Env): { id: string; secret: string } | null {
  const id = env.GOOGLE_CLIENT_ID ?? "";
  const secret = env.GOOGLE_CLIENT_SECRET ?? "";
  return id !== "" && secret !== "" ? { id, secret } : null;
}

/** Where the provider sends the browser back: the public origin (PUBLIC_BASE_URL) and the callback path. */
function redirectUri(env: Env, provider: Provider): string {
  return `${env.PUBLIC_BASE_URL.replace(/\/+$/, "")}/auth/${provider}/callback`;
}

function random(bytes = 32): string {
  return btoa(String.fromCharCode(...crypto.getRandomValues(new Uint8Array(bytes)))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

async function s256(verifier: string): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(verifier)));
  return btoa(String.fromCharCode(...digest)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function cookie(request: Request, name: string): string | null {
  for (const part of (request.headers.get("Cookie") ?? "").split(";")) {
    const [k, ...v] = part.trim().split("=");
    if (k === name) return v.join("=");
  }
  return null;
}

// --- Routes -----------------------------------------------------------------------------

const PATHS = /^\/auth\/(google)(\/callback)?$/;

export function isOAuthRoute(method: string, path: string): boolean {
  return method === "GET" && (PATHS.test(path) || path === "/auth/oauth/status");
}

export async function handleOAuth(request: Request, env: Env): Promise<Response> {
  const url = new URL(request.url);
  if (url.pathname === "/auth/oauth/status") return status(url, env);
  const m = PATHS.exec(url.pathname);
  const provider: Provider = "google";
  if (credentials(env) === null) return detail(404, `${PROVIDERS[provider].label} sign-in is not enabled on this deployment`);
  return m?.[2] === undefined ? redirect(url, env, provider) : callback(request, url, env, provider);
}

/** GET /auth/{provider}: to the provider, with a fresh state, nonce and PKCE verifier. */
async function redirect(url: URL, env: Env, provider: Provider): Promise<Response> {
  const sessionId = url.searchParams.get("session_id");
  const verifierHash = url.searchParams.get("verifier_hash");
  // The query's patterns, as FastAPI's Query(pattern=...) refuses them: 422.
  if (sessionId !== null && !SESSION_ID.test(sessionId)) return Response.json({ detail: [{ loc: ["query", "session_id"], msg: "String should match pattern", type: "string_pattern_mismatch" }] }, { status: 422 });
  if (verifierHash !== null && !HEX_256.test(verifierHash)) return Response.json({ detail: [{ loc: ["query", "verifier_hash"], msg: "String should match pattern", type: "string_pattern_mismatch" }] }, { status: 422 });
  const cred = credentials(env);
  if (cred === null) return detail(404, "Not Found");
  if (sessionId !== null) await handoff(env, `handoff:${sessionId}`).begin(sessionId, verifierHash);
  const state = random();
  const nonce = random();
  const codeVerifier = random();
  await handoff(env, `oauth:${state}`).startFlow(state, { provider, nonce, codeVerifier, sessionId });
  const spec = PROVIDERS[provider];
  const to = new URL(spec.authorize);
  to.search = new URLSearchParams({
    response_type: "code", client_id: cred.id, redirect_uri: redirectUri(env, provider), scope: spec.scope,
    state, nonce, code_challenge: await s256(codeVerifier), code_challenge_method: "S256",
  }).toString();
  return new Response(null, {
    status: 302,
    headers: {
      Location: to.toString(),
      "Set-Cookie": `${STATE_COOKIE}=${state}; Path=/auth; Max-Age=300; HttpOnly; Secure; SameSite=Lax`,
    },
  });
}

interface Identity { readonly email: string; readonly providerId: string; readonly name: string }

/** GET /auth/{provider}/callback: the code for tokens, the tokens for who this is, then a sign-in. */
async function callback(request: Request, url: URL, env: Env, provider: Provider): Promise<Response> {
  const state = url.searchParams.get("state") ?? "";
  const code = url.searchParams.get("code");
  // The state must be the one this browser was sent off with, and still unused.
  const flow = state !== "" && cookie(request, STATE_COOKIE) === state ? await handoff(env, `oauth:${state}`).takeFlow(state) : null;
  if (flow?.provider !== provider) {
    log("auth_oauth_no_flow", { method: provider });
    // A browser that started a sign-in (it has the state cookie) whose state expired, was
    // used, or was another browser's: back to the website to start again. A callback opened
    // with no sign-in at all stays a 400.
    if (cookie(request, STATE_COOKIE) !== null) return toWebsite(env, "/sign-in", { error: "cancelled" });
    return detail(400, CANCELLED);
  }
  const sessionId = flow.sessionId;
  try {
    if (code === null) throw new Refusal(400, CANCELLED);
    const who = await identify(env, provider, code, flow.nonce, flow.codeVerifier);
    // The closed beta: refused on Google's verified email, before any account is made or linked.
    if (!betaAllows(env, who.email)) throw new Refusal(403, BETA_CLOSED);
    return await finish(env, who, provider, sessionId);
  } catch (err) {
    if (!(err instanceof Refusal)) throw err;
    const error = failureCode(err);
    log(sessionId === null ? "auth_oauth_refused" : "auth_oauth_desktop_refused", { method: provider, status: err.status, error });
    if (sessionId === null) return toWebsite(env, "/sign-in", { error });
    // restore_on_login's 401 is the password path's "Invalid credentials"; the provider has
    // already proven who this is.
    const message = err.status === 401 ? "This account was deleted and can no longer be restored." : err.detail;
    await handoff(env, `handoff:${sessionId}`).fail(sessionId, message);
    return toWebsite(env, "/signed-in", { app: "desktop", error });
  }
}

/** The ID token's claims, from the provider's token endpoint. Refusals: 400 (no usable grant), 502 (unreachable). */
async function identify(env: Env, provider: Provider, code: string, nonce: string, codeVerifier: string): Promise<Identity> {
  const cred = credentials(env);
  if (cred === null) throw new Refusal(404, "Not Found");
  let grant: { id_token?: unknown };
  try {
    const response = await fetch(PROVIDERS[provider].token, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded", Accept: "application/json" },
      body: new URLSearchParams({
        grant_type: "authorization_code", code, redirect_uri: redirectUri(env, provider),
        client_id: cred.id, client_secret: cred.secret, code_verifier: codeVerifier,
      }),
    });
    if (response.status >= 500) throw new Refusal(502, UNREACHABLE);
    if (!response.ok) throw new Refusal(400, CANCELLED);
    grant = await response.json();
  } catch (err) {
    if (err instanceof Refusal) throw err;
    log("auth_oauth_unreachable", { method: provider, error_type: err instanceof Error ? err.name : typeof err });
    throw new Refusal(502, UNREACHABLE);
  }
  const claims = idTokenClaims(grant.id_token);
  if (claims === null || claims["aud"] !== cred.id || !PROVIDERS[provider].issuer(String(claims["iss"])) || claims["nonce"] !== nonce
    || typeof claims["exp"] !== "number" || claims["exp"] * 1000 < Date.now()) {
    log("auth_oauth_bad_id_token", { method: provider });
    throw new Refusal(400, CANCELLED);
  }
  const email = typeof claims["email"] === "string" ? normalizeEmail(claims["email"]) : "";
  if (email === "") throw new Refusal(400, "OAuth provider did not return an email");
  // An address Google has not verified would let anyone link themselves to its account.
  if (claims["email_verified"] === false) throw new Refusal(400, "OAuth provider did not return a verified email");
  const name = typeof claims["name"] === "string" && claims["name"] !== ""
    ? claims["name"]
    : [claims["given_name"], claims["family_name"]].filter((p) => typeof p === "string" && p !== "").join(" ");
  return { email, providerId: typeof claims["sub"] === "string" ? claims["sub"] : "", name };
}

function idTokenClaims(token: unknown): Record<string, unknown> | null {
  if (typeof token !== "string") return null;
  const payload = token.split(".")[1];
  if (payload === undefined) return null;
  try {
    const json = atob(payload.replace(/-/g, "+").replace(/_/g, "/").padEnd(Math.ceil(payload.length / 4) * 4, "="));
    const parsed: unknown = JSON.parse(new TextDecoder().decode(Uint8Array.from(json, (c) => c.charCodeAt(0))));
    return typeof parsed === "object" && parsed !== null ? parsed as Record<string, unknown> : null;
  } catch {
    return null;
  }
}

/**
 * The account for this address: linked to the provider if it exists (the server auto-links
 * by email), created without a password if not. Then restore if allowed, and sign in.
 */
async function finish(env: Env, who: Identity, provider: Provider, sessionId: string | null): Promise<Response> {
  const bidx = await emailIndex(env, who.email);
  // The provider's name, if it is one the person could have set themselves (PATCH /auth/me).
  const given = parsePersonName(who.name);
  const name = given.ok ? given.name : null;
  let row = await accountByIndex(env.DIRECTORY, bidx);
  if (row === null) {
    const fresh: AccountRow = { user_id: crypto.randomUUID(), jurisdiction: NEW_ACCOUNT_JURISDICTION, org_id: null, status: "active" };
    const stub = accountOf(env, fresh);
    await stub.create(fresh.user_id, { email: who.email, emailBidx: bidx, name, provider, providerId: who.providerId });
    if (await indexAccount(env.DIRECTORY, { bidx, userId: fresh.user_id, jurisdiction: fresh.jurisdiction })) {
      row = fresh;
      log("auth_oauth_account_created", { method: provider });
    } else {
      // Someone made it meanwhile: theirs stands.
      await stub.purge(fresh.user_id);
      row = await accountByIndex(env.DIRECTORY, bidx);
      if (row === null) throw new Refusal(409, "Email already registered");
    }
  }
  const stub = accountOf(env, row);
  const before = await stub.profile(row.user_id);
  await stub.linkProvider(row.user_id, provider, who.providerId, name);
  const profile = await stub.profile(row.user_id);
  if (profile === null) throw new Refusal(401, "Invalid credentials");
  // The provider filled a name the account lacked: the workspace's lists show it too.
  if (profile.name !== (before?.name ?? null)) await nameChanged(env, row, profile.name);
  await noteActivated(env, row, before?.activated ?? false);
  const restored = await restoreOnLogin(env, row, profile);
  const refreshToken = await stub.startFamily(row.user_id);
  if (refreshToken === null) throw new Refusal(401, "Account has been deleted");
  log("auth_login", { method: provider });
  // The desktop app collects its tokens by polling; the browser only learns it worked.
  if (sessionId !== null) {
    const token = await issueAccess(env, { userId: row.user_id, email: profile.email, orgId: row.org_id, jurisdiction: row.jurisdiction, epoch: profile.epoch });
    await handoff(env, `handoff:${sessionId}`).complete(sessionId, { token, refreshToken, restored });
    return toWebsite(env, "/signed-in", { app: "desktop" });
  }
  // The website: its session in the cookie, never in the URL. It refreshes with it on arrival.
  return toWebsite(env, "/signed-in", restored ? { restored: "1" } : {}, refreshCookie(refreshToken));
}

/** GET /auth/oauth/status: how a desktop sign-in ended; empty while it hasn't. */
async function status(url: URL, env: Env): Promise<Response> {
  const sessionId = url.searchParams.get("session_id");
  const verifier = url.searchParams.get("verifier");
  if (sessionId === null) return Response.json({ detail: [{ loc: ["query", "session_id"], msg: "Field required", type: "missing" }] }, { status: 422 });
  if (!SESSION_ID.test(sessionId)) return Response.json({ detail: [{ loc: ["query", "session_id"], msg: "String should match pattern", type: "string_pattern_mismatch" }] }, { status: 422 });
  if (verifier !== null && !HEX_256.test(verifier)) return Response.json({ detail: [{ loc: ["query", "verifier"], msg: "String should match pattern", type: "string_pattern_mismatch" }] }, { status: 422 });
  const outcome = await handoff(env, `handoff:${sessionId}`).status(sessionId, verifier);
  if (outcome === "forbidden") return detail(403, "Invalid or missing verifier");
  return Response.json(outcome);
}
