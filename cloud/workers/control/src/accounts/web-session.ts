// The website's sign-in (frontend revamp, Phase 3): its refresh token lives in an HttpOnly
// cookie the page's scripts can't read, never in the body or the page's storage. A request
// says it comes from the website with X-Swarm-Client: web (the gateway passes only "web" or
// "desktop"); without it, everything answers as before, the desktop app included.

import { Refusal } from "../lifecycle.ts";
import { BETA_CLOSED, BETA_CLOSED_CODE } from "./beta.ts";

/** __Secure-: only ever set over HTTPS. Scoped to /auth, the only paths that read it. */
export const REFRESH_COOKIE = "__Secure-swarm_refresh";
/** As long as the refresh token itself lives. */
const COOKIE_MAX_AGE_S = 30 * 24 * 60 * 60;
const ATTRIBUTES = "Path=/auth; HttpOnly; Secure; SameSite=Strict";

export const isWeb = (request: Request): boolean => request.headers.get("X-Swarm-Client") === "web";

export const refreshCookie = (token: string): string => `${REFRESH_COOKIE}=${token}; Max-Age=${String(COOKIE_MAX_AGE_S)}; ${ATTRIBUTES}`;
export const clearedCookie = `${REFRESH_COOKIE}=; Max-Age=0; ${ATTRIBUTES}`;

export function cookieValue(request: Request, name: string): string | null {
  for (const part of (request.headers.get("Cookie") ?? "").split(";")) {
    const [k, ...v] = part.trim().split("=");
    if (k === name) return v.join("=");
  }
  return null;
}

/** The website's origin, from WEB_BASE_URL. */
export function websiteOrigin(env: Env): string {
  return new URL(env.WEB_BASE_URL).origin;
}

/** A cookie is spent only by the website itself: its Origin, as the browser sends it. */
export function fromWebsite(request: Request, env: Env): boolean {
  return request.headers.get("Origin") === websiteOrigin(env);
}

/** `path` on the website, with `query`. Only ever WEB_BASE_URL: a redirect goes nowhere else. */
export function websiteUrl(env: Env, path: string, query: Readonly<Record<string, string>> = {}): string {
  const url = new URL(path, `${env.WEB_BASE_URL.replace(/\/+$/, "")}/`);
  for (const [k, v] of Object.entries(query)) url.searchParams.set(k, v);
  return url.toString();
}

/** `response` with the cookie cleared too, for the website. */
export function clearingCookie(request: Request, response: Response): Response {
  if (!isWeb(request)) return response;
  const out = new Response(response.body, response);
  out.headers.append("Set-Cookie", clearedCookie);
  return out;
}

/**
 * A sign-in's TokenResponse, for the website: the refresh token moves from the body into the
 * cookie. Anything else, or for any other client, as it was.
 */
export async function asWebSession(request: Request, response: Response): Promise<Response> {
  if (!isWeb(request) || response.status !== 200) return response;
  const body: unknown = await response.clone().json().catch(() => null);
  if (typeof body !== "object" || body === null || !("refresh_token" in body) || typeof body.refresh_token !== "string") return response;
  const { refresh_token: refreshToken, ...rest } = body as Record<string, unknown> & { refresh_token: string };
  const headers = new Headers(response.headers);
  headers.append("Set-Cookie", refreshCookie(refreshToken));
  headers.set("Cache-Control", "no-store");
  return Response.json(rest, { status: 200, headers });
}

/** A Google sign-in's failure as a short code for the website to explain: never the detail itself in a URL. */
export function failureCode(err: Refusal): string {
  if (err.detail === BETA_CLOSED) return BETA_CLOSED_CODE;
  if (err.status === 502) return "unavailable";
  if (err.status === 401) return "account_gone";
  if (err.status === 409) return "conflict";
  if (err.detail.startsWith("This account was deleted by a workspace administrator")) return "deleted_by_admin";
  if (err.detail.startsWith("This workspace was deleted")) return "workspace_deleted";
  if (err.detail.includes("email")) return "no_verified_email";
  if (err.status === 400) return "cancelled";
  return "failed";
}
