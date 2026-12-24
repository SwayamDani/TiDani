// Beta: Stripe payments (test mode) on top of billing, never required by it. Stripe itself is
// a mocked fetch: no test calls its API. The webhook's signature, its idempotency and each
// event it handles; Checkout and the portal; and how status and change-plan see a payment.

import { env } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import worker from "../src/index.ts";
import { verifySignature } from "../src/stripe.ts";
import { account } from "./helpers.ts";

const KEY = "sk_test_51Fake0123456789abcdefSECRET";
const WHSEC = "whsec_test_0123456789abcdef";
// Enterprise has no price: it is arranged with us.
const PRICES = { STRIPE_PRICE_STARTER: "price_starter_t", STRIPE_PRICE_GROWTH: "price_growth_t" };
const STRIPE = { BILLING_OPEN: "true", STRIPE_SECRET_KEY: KEY, STRIPE_WEBHOOK_SECRET: WHSEC, ...PRICES };

type Json = Record<string, unknown>;
type Sent = { path: string; headers: Headers; form: URLSearchParams };

let sent: Sent[] = [];
let stripeAnswer: (s: Sent) => Response = () => Response.json({});
let logged: string[] = [];

beforeEach(() => {
  sent = [];
  logged = [];
  stripeAnswer = (s) => {
    if (s.path === "/v1/customers") return Response.json({ id: "cus_test_1", object: "customer" });
    if (s.path === "/v1/checkout/sessions") return Response.json({ id: "cs_test_1", url: "https://checkout.stripe.com/c/pay/cs_test_1" });
    if (s.path === "/v1/billing_portal/sessions") return Response.json({ id: "bps_1", url: "https://billing.stripe.com/p/session/test_1" });
    return Response.json({ error: { type: "invalid_request_error" } }, { status: 404 });
  };
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    if (url.hostname !== "api.stripe.com") throw new Error(`unexpected fetch to ${url.origin}`);
    const s = { path: url.pathname, headers: request.headers, form: new URLSearchParams(new TextDecoder().decode(await request.arrayBuffer())) };
    sent.push(s);
    return stripeAnswer(s);
  });
  for (const level of ["log", "warn", "error", "info", "debug"] as const) {
    vi.spyOn(console, level).mockImplementation((...args: unknown[]) => { logged.push(args.map(String).join(" ")); });
  }
});
afterEach(() => {
  vi.restoreAllMocks();
});

const withStripe = (overrides: Json = {}) => ({ ...env, ...STRIPE, ...overrides }) as Env;

async function http(method: string, path: string, body: unknown, headers: Record<string, string>, e: Env = withStripe()): Promise<{ status: number; json: Json; text: string }> {
  const init: RequestInit = { method, headers: { "Content-Type": "application/json", ...headers } };
  if (body !== undefined) init.body = typeof body === "string" ? body : JSON.stringify(body);
  const r = await worker.fetch(new Request(`https://control.internal${path}`, init), e);
  const text = await r.text();
  return { status: r.status, json: text === "" ? {} : JSON.parse(text) as Json, text };
}

const as = (userId: string) => ({ "X-Swarm-User": userId, "X-Swarm-Epoch": "0" });

/** An owner with a workspace, made by subscribe and confirm: no payment. */
async function owner(e: Env = withStripe(), plan = "starter") {
  const userId = crypto.randomUUID();
  const email = `owner-${userId.slice(0, 8)}@example.com`;
  await account(userId, email);
  const sub = await http("POST", "/billing/subscribe", { plan }, as(userId), e);
  expect(sub.status).toBe(201);
  const confirmed = await http("POST", "/billing/confirm", { subscription_id: sub.json["subscription_id"], company_name: "Acme" }, as(userId), e);
  expect(confirmed.status).toBe(200);
  const row = await env.DIRECTORY.prepare("SELECT org_id FROM account_index WHERE user_id = ?").bind(userId).first<{ org_id: string }>();
  return { userId, email, subscriptionId: String(sub.json["subscription_id"]), orgId: row?.org_id ?? "" };
}

/** A member of `orgId`'s workspace, as the directory knows them. */
async function member(orgId: string) {
  const userId = crypto.randomUUID();
  await account(userId);
  await env.DIRECTORY.prepare("UPDATE account_index SET org_id = ? WHERE user_id = ?").bind(orgId, userId).run();
  return userId;
}

const utf8 = new TextEncoder();
async function sign(raw: string, secret = WHSEC, t = Math.floor(Date.now() / 1000)): Promise<string> {
  const key = await crypto.subtle.importKey("raw", utf8.encode(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  const mac = new Uint8Array(await crypto.subtle.sign("HMAC", key, utf8.encode(`${String(t)}.${raw}`)));
  return `t=${String(t)},v1=${[...mac].map((b) => b.toString(16).padStart(2, "0")).join("")}`;
}

let created = Math.floor(Date.now() / 1000);
function event(type: string, object: Json, id = `evt_${crypto.randomUUID().replace(/-/g, "")}`): string {
  created += 1;
  return JSON.stringify({ id, object: "event", type, livemode: false, created, data: { object } });
}

async function deliver(raw: string, signature?: string, e: Env = withStripe()) {
  return http("POST", "/billing/stripe/webhook", raw, { "Stripe-Signature": signature ?? await sign(raw) }, e);
}

const billing = (subscriptionId: string) =>
  env.DIRECTORY.prepare("SELECT * FROM stripe_billing WHERE subscription_id = ?").bind(subscriptionId).first<Json>();

function stripeSubscription(subscriptionId: string, overrides: Json = {}): Json {
  return {
    id: `sub_${subscriptionId}`, object: "subscription", customer: "cus_test_1", status: "active", metadata: { subscription_id: subscriptionId },
    items: { data: [{ price: { id: PRICES.STRIPE_PRICE_GROWTH }, current_period_end: 1_900_000_000 }] }, ...overrides,
  };
}

const noSecretsLogged = () => {
  const all = logged.join("\n");
  expect(all).not.toContain(KEY);
  expect(all).not.toContain("sk_test_");
  expect(all).not.toContain(WHSEC);
  expect(all).not.toContain("@example.com");
};

describe("without Stripe set up", () => {
  const bare = () => ({ ...env, BILLING_OPEN: "true", STRIPE_SECRET_KEY: "", STRIPE_WEBHOOK_SECRET: "" }) as Env;

  it("still makes a workspace by subscribe and confirm, and status says payments are not configured", async () => {
    const o = await owner(bare());
    expect(o.orgId).not.toBe("");
    const status = await http("GET", "/billing/status", undefined, as(o.userId), bare());
    expect(status.json).toEqual({
      status: "active", plan: "starter", plan_type: "cloud",
      payment: { state: "none", plan: null, renews_at: null, can_manage: false, configured: false },
      limits: { people: 5, computers: 3, per_person: 1, servers: 0 }, usage: { people: 1, computers: 0, servers: 0 },
    });
    expect(sent).toHaveLength(0);
  });

  it("answers 409 on checkout and portal and 400 on the webhook when payments are not set up", async () => {
    const o = await owner(bare());
    const want = { status: 409, detail: "Payments are not set up yet." };
    const checkout = await http("POST", "/billing/stripe/checkout", { plan: "growth" }, as(o.userId), bare());
    const portal = await http("POST", "/billing/stripe/portal", undefined, as(o.userId), bare());
    const hook = await deliver(event("invoice.paid", {}), undefined, bare());
    for (const r of [checkout, portal]) expect({ status: r.status, detail: r.json["detail"] }).toEqual(want);
    expect(hook.status).toBe(400);
    // A plan without its price is not set up either.
    const noPrice = await http("POST", "/billing/stripe/checkout", { plan: "growth" }, as(o.userId), withStripe({ STRIPE_PRICE_GROWTH: "" }));
    expect(noPrice.status).toBe(409);
    expect(sent).toHaveLength(0);
  });

  it("is shut while BILLING_OPEN is not \"true\": every route refuses, whatever is configured", async () => {
    const shut = withStripe({ BILLING_OPEN: "false" });
    const o = await owner(shut);
    const checkout = await http("POST", "/billing/stripe/checkout", { plan: "growth" }, as(o.userId), shut);
    const portal = await http("POST", "/billing/stripe/portal", undefined, as(o.userId), shut);
    for (const r of [checkout, portal]) expect({ status: r.status, detail: r.json["detail"] }).toEqual({ status: 409, detail: "Billing is closed while TiDani is in beta." });
    expect((await deliver(event("invoice.paid", {}), undefined, shut)).status).toBe(400);
    const status = await http("GET", "/billing/status", undefined, as(o.userId), shut);
    expect((status.json["payment"] as Json)["configured"]).toBe(false);
    expect(sent).toHaveLength(0);
  });

  it("refuses a live key, says so without it, and stays off", async () => {
    const live = "sk_live_51RealLooking0123456789";
    const e = withStripe({ STRIPE_SECRET_KEY: live });
    const o = await owner(e);
    const r = await http("POST", "/billing/stripe/checkout", { plan: "growth" }, as(o.userId), e);
    expect(r.status).toBe(409);
    expect(sent).toHaveLength(0);
    expect(logged.some((l) => l.includes("stripe_key_refused") && l.includes("live_mode_key"))).toBe(true);
    expect(logged.join("\n")).not.toContain("sk_live_");
  });
});

describe("POST /billing/stripe/checkout", () => {
  it("opens a subscription Checkout Session with the right fields, a new customer by the account's email, and returns its url", async () => {
    const o = await owner();
    const r = await http("POST", "/billing/stripe/checkout", { plan: "growth" }, as(o.userId));
    expect(r.status).toBe(200);
    expect(r.json).toEqual({ url: "https://checkout.stripe.com/c/pay/cs_test_1" });

    expect(sent.map((s) => s.path)).toEqual(["/v1/customers", "/v1/checkout/sessions"]);
    for (const s of sent) {
      expect(s.headers.get("Authorization")).toBe(`Bearer ${KEY}`);
      expect(s.headers.get("Content-Type")).toBe("application/x-www-form-urlencoded");
      expect(s.headers.get("Stripe-Version")).toMatch(/^\d{4}-\d{2}-\d{2}\.\w+$/);
      expect(s.headers.get("Idempotency-Key")).not.toBeNull();
    }
    const [customer, session] = sent;
    expect(customer?.form.get("email")).toBe(o.email);
    expect(customer?.form.get("metadata[subscription_id]")).toBe(o.subscriptionId);
    expect(Object.fromEntries(session?.form ?? [])).toEqual({
      mode: "subscription",
      customer: "cus_test_1",
      client_reference_id: o.subscriptionId,
      "line_items[0][price]": PRICES.STRIPE_PRICE_GROWTH,
      "line_items[0][quantity]": "1",
      "subscription_data[metadata][subscription_id]": o.subscriptionId,
      "subscription_data[metadata][plan]": "growth",
      "metadata[subscription_id]": o.subscriptionId,
      "metadata[plan]": "growth",
      allow_promotion_codes: "false",
      success_url: `${env.WEB_BASE_URL}/workspace/billing?payment=success`,
      cancel_url: `${env.WEB_BASE_URL}/workspace/billing?payment=cancelled`,
    });
    expect((await billing(o.subscriptionId))?.["stripe_customer_id"]).toBe("cus_test_1");

    // Again: the same customer, none made.
    sent = [];
    const again = await http("POST", "/billing/stripe/checkout", { plan: "starter", return_path: "/dashboard" }, as(o.userId));
    expect(again.status).toBe(200);
    expect(sent.map((s) => s.path)).toEqual(["/v1/checkout/sessions"]);
    expect(sent[0]?.form.get("success_url")).toBe(`${env.WEB_BASE_URL}/dashboard?payment=success`);
    noSecretsLogged();
  });

  it("takes only a listed return path and a plan", async () => {
    const o = await owner();
    for (const return_path of ["https://evil.test/", "//evil.test", "/workspace/billing/../../x", 7]) {
      const r = await http("POST", "/billing/stripe/checkout", { plan: "growth", return_path }, as(o.userId));
      expect(r.status).toBe(422);
    }
    expect((await http("POST", "/billing/stripe/checkout", { plan: "gold" }, as(o.userId))).status).toBe(422);
    expect((await http("POST", "/billing/stripe/checkout", {}, as(o.userId))).status).toBe(422);
    expect(sent).toHaveLength(0);
  });

  it("is the subscription owner's only: a member gets 403, someone with none 404, nobody 401", async () => {
    const o = await owner();
    expect((await http("POST", "/billing/stripe/checkout", { plan: "growth" }, as(await member(o.orgId)))).status).toBe(403);
    const loner = crypto.randomUUID();
    await account(loner);
    expect((await http("POST", "/billing/stripe/checkout", { plan: "growth" }, as(loner))).status).toBe(404);
    expect((await http("POST", "/billing/stripe/checkout", { plan: "growth" }, {})).status).toBe(401);
    expect(sent).toHaveLength(0);
  });

  it("answers 502 with a plain message when Stripe refuses, logging only the error's type and code", async () => {
    const o = await owner();
    stripeAnswer = () => Response.json({ error: { type: "invalid_request_error", code: "resource_missing", message: `No such price; key ${KEY} for ${o.email}` } }, { status: 400 });
    const r = await http("POST", "/billing/stripe/checkout", { plan: "growth" }, as(o.userId));
    expect(r.status).toBe(502);
    expect(r.json).toEqual({ detail: "The payment service is unavailable; try again in a moment." });
    expect(logged.some((l) => l.includes("stripe_api_error") && l.includes("resource_missing"))).toBe(true);
    expect(logged.join("\n")).not.toContain("No such price");
    noSecretsLogged();
  });

  it("is refused once the subscription is paid for: the portal changes it", async () => {
    const o = await owner();
    await http("POST", "/billing/stripe/checkout", { plan: "growth" }, as(o.userId));
    expect((await deliver(event("customer.subscription.created", stripeSubscription(o.subscriptionId)))).status).toBe(200);
    const r = await http("POST", "/billing/stripe/checkout", { plan: "starter" }, as(o.userId));
    expect(r.status).toBe(409);
    expect(r.json["detail"]).toBe("Change your plan in the payment portal.");
  });

  it("never sells Enterprise: 409 contact_sales, with Stripe set up or not, and nothing sent", async () => {
    const o = await owner();
    for (const e of [withStripe(), { ...env, STRIPE_SECRET_KEY: "" } as Env]) {
      const r = await http("POST", "/billing/stripe/checkout", { plan: "enterprise" }, as(o.userId), e);
      expect({ status: r.status, json: r.json }).toEqual({ status: 409, json: { detail: "Enterprise is arranged with us: contact us.", code: "contact_sales" } });
    }
    expect(sent).toHaveLength(0);
  });

  it("is set up with the two priced plans alone: no enterprise price is needed", async () => {
    const o = await owner();
    const status = await http("GET", "/billing/status", undefined, as(o.userId));
    expect((status.json["payment"] as Json)["configured"]).toBe(true);
    // Even one left in an environment's vars sells nothing.
    const r = await http("POST", "/billing/stripe/checkout", { plan: "enterprise" }, as(o.userId), withStripe({ STRIPE_PRICE_ENTERPRISE: "price_enterprise_t" }));
    expect(r.json["code"]).toBe("contact_sales");
  });
});

describe("POST /billing/stripe/portal", () => {
  it("is a 409 before there is a customer, then the portal's url returning to the website", async () => {
    const o = await owner();
    const none = await http("POST", "/billing/stripe/portal", undefined, as(o.userId));
    expect(none.status).toBe(409);
    expect(sent).toHaveLength(0);

    await http("POST", "/billing/stripe/checkout", { plan: "growth" }, as(o.userId));
    sent = [];
    const r = await http("POST", "/billing/stripe/portal", undefined, as(o.userId));
    expect(r.status).toBe(200);
    expect(r.json).toEqual({ url: "https://billing.stripe.com/p/session/test_1" });
    expect(sent.map((s) => s.path)).toEqual(["/v1/billing_portal/sessions"]);
    expect(Object.fromEntries(sent[0]?.form ?? [])).toEqual({ customer: "cus_test_1", return_url: `${env.WEB_BASE_URL}/workspace/billing` });
    expect((await http("POST", "/billing/stripe/portal", undefined, as(await member(o.orgId)))).status).toBe(403);
    noSecretsLogged();
  });
});

describe("the webhook's signature", () => {
  const raw = event("invoice.paid", { id: "in_1" });

  it("takes a valid one", async () => {
    const r = await deliver(raw);
    expect(r.status).toBe(200);
    expect(r.json).toEqual({ received: true });
  });

  it("refuses with a bare 400: a wrong secret, a tampered body, a stale or future timestamp, none at all, garbage", async () => {
    const now = Math.floor(Date.now() / 1000);
    const tampered = raw.replace("in_1", "in_2");
    const cases: [string, string | undefined][] = [
      [raw, await sign(raw, "whsec_wrong")],
      [tampered, await sign(raw)],
      [raw, await sign(raw, WHSEC, now - 400)],
      [raw, await sign(raw, WHSEC, now + 400)],
      [raw, ""],
      [raw, "t=abc,v1=zz"],
      [raw, `t=${String(now)}`],
    ];
    for (const [body, signature] of cases) {
      const r = await deliver(body, signature);
      expect(r.status).toBe(400);
      expect(r.text).toBe("");
    }
    const missing = await http("POST", "/billing/stripe/webhook", raw, {});
    expect(missing.status).toBe(400);
    expect(missing.text).toBe("");
  });

  it("checks the body's own bytes and any of several v1s", async () => {
    const body = utf8.encode('{"id":"evt_x", "note":"café"}');
    const t = Math.floor(Date.now() / 1000);
    const good = await sign(new TextDecoder().decode(body), WHSEC, t);
    const header = `t=${String(t)},v1=${"0".repeat(64)},${good.split(",")[1] ?? ""}`;
    expect(await verifySignature(body, header, WHSEC, t)).toBe(true);
    expect(await verifySignature(body, header, WHSEC, t + 301)).toBe(false);
    expect(await verifySignature(body, null, WHSEC, t)).toBe(false);
  });
});

describe("the webhook's events", () => {
  it("applies each handled event, in turn", async () => {
    const o = await owner();
    await http("POST", "/billing/stripe/checkout", { plan: "growth" }, as(o.userId));

    expect((await deliver(event("checkout.session.completed", {
      object: "checkout.session", mode: "subscription", payment_status: "paid", client_reference_id: o.subscriptionId,
      customer: "cus_test_1", subscription: `sub_${o.subscriptionId}`, metadata: { subscription_id: o.subscriptionId, plan: "growth" },
    }))).status).toBe(200);
    expect(await billing(o.subscriptionId)).toMatchObject({
      stripe_customer_id: "cus_test_1", stripe_subscription_id: `sub_${o.subscriptionId}`, payment_state: "active", paid_plan: "growth",
    });
    expect(logged.some((l) => l.includes("billing_payment_state_changed") && l.includes(o.subscriptionId))).toBe(true);
    // What is paid for is the workspace's plan.
    const plans = async () => [
      (await env.DIRECTORY.prepare("SELECT plan FROM subscriptions WHERE id = ?").bind(o.subscriptionId).first<{ plan: string }>())?.plan,
      (await env.DIRECTORY.prepare("SELECT plan FROM org_index WHERE org_id = ?").bind(o.orgId).first<{ plan: string }>())?.plan,
    ];
    expect(await plans()).toEqual(["growth", "growth"]);

    await deliver(event("customer.subscription.updated", stripeSubscription(o.subscriptionId, {
      items: { data: [{ price: { id: PRICES.STRIPE_PRICE_STARTER }, current_period_end: 1_950_000_000 }] },
    })));
    expect(await billing(o.subscriptionId)).toMatchObject({ payment_state: "active", paid_plan: "starter", current_period_end: 1_950_000_000_000 });
    expect(await plans()).toEqual(["starter", "starter"]);

    // An invoice names its subscription under parent.subscription_details (2025-03-31 on).
    const invoice = (over: Json = {}) => ({
      object: "invoice", customer: "cus_test_1",
      parent: { type: "subscription_details", subscription_details: { subscription: `sub_${o.subscriptionId}`, metadata: { subscription_id: o.subscriptionId } } },
      lines: { data: [{ period: { start: 1_950_000_000, end: 1_952_592_000 } }] }, ...over,
    });
    await deliver(event("invoice.payment_failed", invoice()));
    expect(await billing(o.subscriptionId)).toMatchObject({ payment_state: "past_due" });
    await deliver(event("invoice.paid", invoice()));
    expect(await billing(o.subscriptionId)).toMatchObject({ payment_state: "active", current_period_end: 1_952_592_000_000 });

    await deliver(event("customer.subscription.deleted", stripeSubscription(o.subscriptionId, {
      status: "canceled", items: { data: [{ price: { id: PRICES.STRIPE_PRICE_STARTER }, current_period_end: 1_952_592_000 }] },
    })));
    expect(await billing(o.subscriptionId)).toMatchObject({ payment_state: "canceled" });
    // A canceled payment leaves the workspace and its plan alone.
    expect(await plans()).toEqual(["starter", "starter"]);
    const status = await http("GET", "/billing/status", undefined, as(o.userId));
    expect(status.json["payment"]).toEqual({ state: "canceled", plan: "starter", renews_at: null, can_manage: true, configured: true });
  });

  it("finds the subscription by Stripe's ids when an event has no metadata", async () => {
    const o = await owner();
    await deliver(event("customer.subscription.created", stripeSubscription(o.subscriptionId, { id: `sub_meta_less_${o.subscriptionId.slice(0, 8)}` })));
    await deliver(event("invoice.payment_failed", { object: "invoice", customer: "cus_test_1", subscription: `sub_meta_less_${o.subscriptionId.slice(0, 8)}` }));
    expect(await billing(o.subscriptionId)).toMatchObject({ payment_state: "past_due", stripe_subscription_id: `sub_meta_less_${o.subscriptionId.slice(0, 8)}` });
  });

  it("never lets an older event undo a newer one", async () => {
    const o = await owner();
    const older = event("customer.subscription.updated", stripeSubscription(o.subscriptionId, { id: `sub_order_${o.subscriptionId.slice(0, 8)}`, status: "past_due" }));
    const newer = event("customer.subscription.updated", stripeSubscription(o.subscriptionId, { id: `sub_order_${o.subscriptionId.slice(0, 8)}`, status: "active" }));
    await deliver(newer);
    await deliver(older);
    expect(await billing(o.subscriptionId)).toMatchObject({ payment_state: "active" });
  });

  it("applies an event once: a redelivery is acknowledged and not applied again", async () => {
    const o = await owner();
    const raw = event("customer.subscription.created", stripeSubscription(o.subscriptionId, { id: `sub_replay_${o.subscriptionId.slice(0, 8)}` }));
    expect((await deliver(raw)).status).toBe(200);
    expect(await billing(o.subscriptionId)).toMatchObject({ payment_state: "active" });
    await env.DIRECTORY.prepare("UPDATE stripe_billing SET payment_state = 'none', stripe_event_at = 0 WHERE subscription_id = ?").bind(o.subscriptionId).run();
    const again = await deliver(raw);
    expect(again.status).toBe(200);
    expect(again.json).toEqual({ received: true });
    expect(await billing(o.subscriptionId)).toMatchObject({ payment_state: "none" });
    const id = (JSON.parse(raw) as Json)["id"];
    expect(await env.DIRECTORY.prepare("SELECT COUNT(*) AS n FROM stripe_events WHERE id = ?").bind(id).first<{ n: number }>()).toEqual({ n: 1 });
  });

  it("acknowledges and ignores an event it doesn't handle, and a live-mode one", async () => {
    const o = await owner();
    const unknown = event("customer.created", { id: "cus_x", metadata: { subscription_id: o.subscriptionId } });
    expect((await deliver(unknown)).json).toEqual({ received: true });
    const live = JSON.stringify({ ...(JSON.parse(event("customer.subscription.created", stripeSubscription(o.subscriptionId))) as Json), livemode: true });
    expect((await deliver(live)).status).toBe(200);
    expect(await billing(o.subscriptionId)).toBeNull();
    const id = (JSON.parse(unknown) as Json)["id"];
    expect(await env.DIRECTORY.prepare("SELECT 1 AS n FROM stripe_events WHERE id = ?").bind(id).first()).toEqual({ n: 1 });
  });
});

describe("status and change-plan with a payment", () => {
  it("shows the owner everything and a member only the state and plan", async () => {
    const o = await owner();
    await http("POST", "/billing/stripe/checkout", { plan: "growth" }, as(o.userId));
    await deliver(event("customer.subscription.created", stripeSubscription(o.subscriptionId)));
    const mine = await http("GET", "/billing/status", undefined, as(o.userId));
    expect(mine.json).toEqual({
      status: "active", plan: "growth", plan_type: "cloud",
      payment: { state: "active", plan: "growth", renews_at: 1_900_000_000_000, can_manage: true, configured: true },
      limits: { people: 25, computers: 15, per_person: 3, servers: 1 }, usage: { people: 1, computers: 0, servers: 0 },
    });
    const theirs = await http("GET", "/billing/status", undefined, as(await member(o.orgId)));
    expect(theirs.json).toEqual({ status: "active", plan: "growth", plan_type: "cloud", payment: { state: "active", plan: "growth" }, limits: { people: 25, computers: 15, per_person: 3, servers: 1 } });
  });

  it("changes an unpaid plan as before, and refuses a paid one with 409", async () => {
    const o = await owner();
    const free = await http("POST", "/billing/change-plan", { plan: "growth" }, as(o.userId));
    expect(free.status).toBe(200);
    expect(free.json["plan"]).toBe("growth");

    await deliver(event("customer.subscription.created", stripeSubscription(o.subscriptionId, { id: `sub_cp_${o.subscriptionId.slice(0, 8)}`, status: "past_due" })));
    const paid = await http("POST", "/billing/change-plan", { plan: "starter" }, as(o.userId));
    expect(paid.status).toBe(409);
    expect(paid.json).toEqual({ detail: "Change your plan in the payment portal." });

    await deliver(event("customer.subscription.deleted", stripeSubscription(o.subscriptionId, { id: `sub_cp_${o.subscriptionId.slice(0, 8)}`, status: "canceled" })));
    expect((await http("POST", "/billing/change-plan", { plan: "starter" }, as(o.userId))).status).toBe(200);
  });
});
