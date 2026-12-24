// Stripe, over its REST API with fetch (no SDK), in TEST MODE only for the beta. Its config
// (STRIPE_SECRET_KEY and STRIPE_WEBHOOK_SECRET, secrets; STRIPE_PRICE_STARTER and
// STRIPE_PRICE_GROWTH, vars: Enterprise has no price, it is arranged with us), a POST
// to it, and a webhook's signature. Payments are an optional layer: without the config the
// payment routes answer 409 (the webhook 400) and nothing else changes. BILLING_OPEN must also
// be "true": in the beta it is "false" and billing is shut.
//
// Never logged: the key, the webhook secret, a customer's email, or Stripe's error bodies
// (beyond their type and code).

import { log } from "./log.ts";

/** The API version every call and the webhook endpoint (scripts/stripe-test-setup.mjs) use. */
export const STRIPE_API_VERSION = "2025-09-30.clover";
const API = "https://api.stripe.com/v1";
const TIMEOUT_MS = 10_000;
/** How far a webhook's timestamp may be from now (Stripe's own default). */
export const SIGNATURE_TOLERANCE_S = 300;

/** The plans a payment can be for, as Stripe's events may name them. */
export const PAID_PLANS = ["starter", "growth", "enterprise"] as const;
export type PaidPlan = (typeof PAID_PLANS)[number];
/** The plans with a price, sold by Checkout. Enterprise has none: it is arranged with us. */
export const PRICED_PLANS = ["starter", "growth"] as const satisfies readonly PaidPlan[];
export type PricedPlan = (typeof PRICED_PLANS)[number];

export interface StripeConfig {
  readonly key: string;
  readonly webhookSecret: string | null;
  readonly prices: Readonly<Record<PricedPlan, string | null>>;
}

type StripeEnv = Partial<Pick<Env, "STRIPE_SECRET_KEY" | "STRIPE_WEBHOOK_SECRET" | "STRIPE_PRICE_STARTER" | "STRIPE_PRICE_GROWTH">> & { readonly BILLING_OPEN?: string };

/**
 * The master switch: BILLING_OPEN is "true" only when payments may be taken. TiDani is in beta
 * with billing shut ("false"), whatever else is configured: every payment route then refuses.
 */
export function billingOpen(env: unknown): boolean {
  return (env as StripeEnv).BILLING_OPEN === "true";
}

const warned = new WeakSet<object>();

const value = (v: string | undefined): string | null => (v === undefined || v.trim() === "" ? null : v.trim());

/** The config, or null if there is no usable key. A live key is refused, said once per env. */
export function stripeConfig(env: Env): StripeConfig | null {
  // Partial: a var left out of an environment's wrangler.jsonc is absent, not "".
  if (!billingOpen(env)) return null;
  const e: StripeEnv = env;
  const key = value(e.STRIPE_SECRET_KEY);
  if (key === null) return null;
  if (!key.startsWith("sk_test_")) {
    if (!warned.has(env)) {
      warned.add(env);
      // Never the key itself, nor any of it.
      console.warn(JSON.stringify({
        event: "stripe_key_refused",
        reason: key.startsWith("sk_live_") || key.startsWith("rk_live_") ? "live_mode_key" : "not_a_test_secret_key",
        message: "STRIPE_SECRET_KEY must be a test-mode secret key (sk_test_...) in this phase: payments are off.",
      }));
    }
    return null;
  }
  return {
    key,
    webhookSecret: value(e.STRIPE_WEBHOOK_SECRET),
    prices: { starter: value(e.STRIPE_PRICE_STARTER), growth: value(e.STRIPE_PRICE_GROWTH) },
  };
}

/** The plan a Stripe price id is, by the STRIPE_PRICE_* vars; null for one we don't sell. */
export function planOfPrice(config: StripeConfig, priceId: string | null): PricedPlan | null {
  if (priceId === null) return null;
  return PRICED_PLANS.find((p) => config.prices[p] === priceId) ?? null;
}

/** A Stripe call that failed: what may be logged of it. */
export class StripeError extends Error {
  constructor(readonly status: number, readonly type: string, readonly code: string | null) {
    super(`stripe: ${type}`);
    this.name = "StripeError";
  }
}

type Params = { readonly [k: string]: string | number | boolean | Params | readonly (string | Params)[] | undefined };

/** Stripe's form encoding: nested keys in brackets, arrays by index. */
export function formOf(params: Params, into = new URLSearchParams(), prefix = ""): URLSearchParams {
  for (const [k, v] of Object.entries(params)) {
    if (v === undefined) continue;
    const name = prefix === "" ? k : `${prefix}[${k}]`;
    if (Array.isArray(v)) {
      (v as readonly (string | Params)[]).forEach((item, i) => {
        if (typeof item === "object") formOf(item, into, `${name}[${String(i)}]`);
        else into.append(`${name}[${String(i)}]`, item);
      });
    } else if (typeof v === "object") {
      formOf(v as Params, into, name);
    } else {
      into.append(name, String(v));
    }
  }
  return into;
}

/** POST `path` (e.g. "/checkout/sessions"), idempotently. Throws a StripeError, logged by type and code only. */
export async function stripePost(config: StripeConfig, path: string, params: Params, idempotencyKey: string): Promise<Record<string, unknown>> {
  let response: Response;
  try {
    response = await fetch(`${API}${path}`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${config.key}`,
        "Content-Type": "application/x-www-form-urlencoded",
        "Stripe-Version": STRIPE_API_VERSION,
        "Idempotency-Key": idempotencyKey,
      },
      body: formOf(params).toString(),
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
  } catch (err) {
    const type = err instanceof Error && (err.name === "TimeoutError" || err.name === "AbortError") ? "timeout" : "unreachable";
    log("stripe_api_error", { path, status: 0, type });
    throw new StripeError(0, type, null);
  }
  let body: unknown = null;
  try {
    body = await response.json();
  } catch {
    // not JSON: judged by its status alone
  }
  const record = typeof body === "object" && body !== null ? (body as Record<string, unknown>) : {};
  if (!response.ok) {
    const error = typeof record["error"] === "object" && record["error"] !== null ? (record["error"] as Record<string, unknown>) : {};
    const type = typeof error["type"] === "string" ? error["type"] : "unknown";
    const code = typeof error["code"] === "string" ? error["code"] : null;
    log("stripe_api_error", { path, status: response.status, type, ...(code === null ? {} : { code }) });
    throw new StripeError(response.status, type, code);
  }
  return record;
}

// --- Webhook signatures --------------------------------------------------------------------

const utf8 = new TextEncoder();

function hex(bytes: ArrayBuffer): string {
  return [...new Uint8Array(bytes)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

/** Equal strings, in time that depends on their length only. */
function sameText(a: string, b: string): boolean {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
}

/**
 * Whether `header` (Stripe-Signature: `t=…,v1=…[,v1=…]`) signs `raw`, the body's own bytes:
 * HMAC-SHA256 with the endpoint's secret over `${t}.${raw}`, a v1 equal to it, and `t` within
 * the tolerance of `nowS`.
 */
export async function verifySignature(raw: Uint8Array, header: string | null, secret: string, nowS = Math.floor(Date.now() / 1000)): Promise<boolean> {
  if (header === null || header === "") return false;
  let t: string | null = null;
  const v1: string[] = [];
  for (const part of header.split(",")) {
    const at = part.indexOf("=");
    if (at <= 0) continue;
    const k = part.slice(0, at).trim();
    const v = part.slice(at + 1).trim();
    if (k === "t") t = v;
    else if (k === "v1") v1.push(v.toLowerCase());
  }
  if (t === null || !/^\d{1,12}$/.test(t) || v1.length === 0) return false;
  if (Math.abs(nowS - Number(t)) > SIGNATURE_TOLERANCE_S) return false;
  const key = await crypto.subtle.importKey("raw", utf8.encode(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  const prefix = utf8.encode(`${t}.`);
  const signed = new Uint8Array(prefix.length + raw.length);
  signed.set(prefix, 0);
  signed.set(raw, prefix.length);
  const expected = hex(await crypto.subtle.sign("HMAC", key, signed));
  // Every candidate compared, the outcome read only at the end.
  let ok = false;
  for (const candidate of v1) ok = sameText(candidate, expected) || ok;
  return ok;
}
