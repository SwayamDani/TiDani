// P2.1: what stands between the internet and the sign-in endpoints: a rate limit per address
// and Turnstile. Everything else is the WAF's (cloud/infra, the zone's managed ruleset).

import type { Config } from "./config.ts";

/** The endpoints an attacker can hammer without an account: rate-limited, and behind Turnstile. */
export const PROTECTED_PATHS: ReadonlySet<string> = new Set(["/auth/register", "/auth/login", "/auth/request-otp"]);

/**
 * P7: the rest of what the server rate-limited per address (slowapi), now the gateway's to
 * limit: guessing an OTP or an invite, and checkout's password check, and a server's enrollment key. Not behind Turnstile,
 * which only the sign-in pages render.
 */
export const LIMITED_PATHS: ReadonlySet<string> = new Set(["/auth/set-password", "/auth/accept-invite", "/auth/resend-invite", "/billing/checkout", "/aligner/enroll"]);

/** The rate-limit binding's own setting (wrangler.jsonc), for the 429 text. */
const LIMIT_TEXT = "10 per 1 minute";
/** The header a client sends the Turnstile token in. */
export const TURNSTILE_HEADER = "CF-Turnstile-Response";
const SITEVERIFY = "https://challenges.cloudflare.com/turnstile/v0/siteverify";

export function isProtected(request: Request, url: URL): boolean {
  return request.method === "POST" && PROTECTED_PATHS.has(url.pathname);
}

export function isLimited(request: Request, url: URL): boolean {
  return request.method === "POST" && (PROTECTED_PATHS.has(url.pathname) || LIMITED_PATHS.has(url.pathname));
}

export function clientAddress(request: Request): string {
  return request.headers.get("CF-Connecting-IP") ?? "unknown";
}

/** A 429 as the server's own limiter (slowapi) answers it, or null to go on. */
export async function rateLimited(request: Request, url: URL, limiter: RateLimit): Promise<Response | null> {
  const { success } = await limiter.limit({ key: `${url.pathname}:${clientAddress(request)}` });
  if (success) return null;
  return Response.json({ error: `Rate limit exceeded: ${LIMIT_TEXT}` }, { status: 429, headers: { "Retry-After": "60" } });
}

async function turnstilePasses(request: Request, secret: string): Promise<boolean> {
  const token = request.headers.get(TURNSTILE_HEADER);
  if (!token) return false;
  const form = new FormData();
  form.set("secret", secret);
  form.set("response", token);
  form.set("remoteip", clientAddress(request));
  try {
    const response = await fetch(SITEVERIFY, { method: "POST", body: form });
    if (!response.ok) return false;
    const outcome: { success?: unknown } = await response.json();
    return outcome.success === true;
  } catch {
    return false;
  }
}

/**
 * Turnstile on a protected request: a 403 to send back, or null to go on. In `shadow` the
 * check runs and is only logged, so it can be watched before clients are made to send it.
 */
export async function turnstileRefusal(request: Request, config: Config): Promise<Response | null> {
  if (config.turnstile === "off" || config.turnstileSecret === undefined) return null;
  if (await turnstilePasses(request, config.turnstileSecret)) return null;
  if (config.turnstile === "shadow") {
    console.log(JSON.stringify({ event: "turnstile_failed", mode: "shadow", route: new URL(request.url).pathname }));
    return null;
  }
  return Response.json({ detail: "Verification failed" }, { status: 403 });
}
