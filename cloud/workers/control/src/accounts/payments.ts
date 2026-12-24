// Beta: paying for a subscription with Stripe (TEST MODE only), on top of billing.ts and never
// required by it: a workspace is still made by /billing/subscribe and /billing/confirm without
// paying. Checkout and the billing portal are Stripe's hosted pages; what they end in comes
// back by webhook into stripe_billing (0005_stripe_billing.sql), by our subscription id.
//
//   POST /billing/stripe/checkout {plan, return_path?} -> {url}   the subscription's owner (not Enterprise: 409 contact_sales)
//   POST /billing/stripe/portal                         -> {url}   the subscription's owner
//   POST /billing/stripe/webhook                        Stripe's, by its Stripe-Signature
//
// Without the config (stripe.ts) these answer 409 (the webhook 400) and nothing else changes.

import type { AccountRow } from "../directory.ts";
import { Refusal } from "../lifecycle.ts";
import { log } from "../log.ts";
import {
  billingOpen, PAID_PLANS, type PaidPlan, planOfPrice, PRICED_PLANS, type PricedPlan, stripeConfig, type StripeConfig, StripeError, stripePost, verifySignature,
} from "../stripe.ts";
import { accountOf, current, detail, dictBody, unprocessable, UUID } from "./common.ts";
import { contactSales } from "./plan-limits.ts";

export type PaymentState = "none" | "incomplete" | "active" | "past_due" | "canceled";
/** A paid plan is changed in Stripe's portal only, while it is being paid for. */
export const PAID_STATES: ReadonlySet<string> = new Set(["active", "past_due"]);

const NOT_SET_UP = "Payments are not set up yet.";
const BILLING_CLOSED = "Billing is closed while TiDani is in beta.";
const refusalFor = (env: Env): string => (billingOpen(env) ? NOT_SET_UP : BILLING_CLOSED);
const UNREACHABLE = "The payment service is unavailable; try again in a moment.";
/** Where Stripe sends the browser back: on the website only, one of these pages. */
const RETURN_PATHS: readonly string[] = ["/workspace/billing", "/dashboard"];
const DEFAULT_RETURN = "/workspace/billing";
/** A webhook body bigger than this is not Stripe's. */
const MAX_WEBHOOK_BYTES = 1 << 20;

type Billing = {
  subscription_id: string; stripe_customer_id: string | null; stripe_subscription_id: string | null;
  payment_state: PaymentState; paid_plan: PaidPlan | null; current_period_end: number | null; stripe_event_at: number | null;
};

const webUrl = (env: Env, path: string, query: string): string => `${env.WEB_BASE_URL.replace(/\/+$/, "")}${path}${query}`;

/** Ready to take a payment: a test key, the webhook's secret, and every priced plan's price (Enterprise has none). */
export function paymentsConfigured(env: Env): boolean {
  const config = stripeConfig(env);
  return config !== null && config.webhookSecret !== null && PRICED_PLANS.every((p) => config.prices[p] !== null);
}

export async function billingOf(env: Env, subscriptionId: string): Promise<Billing | null> {
  return env.DIRECTORY.prepare("SELECT * FROM stripe_billing WHERE subscription_id = ?").bind(subscriptionId).first<Billing>();
}

/** GET /billing/status's `payment`: the whole of it for the subscription's owner, its state and plan for anyone else. */
export async function paymentStatus(env: Env, subscriptionId: string | null, owner: boolean): Promise<Record<string, unknown>> {
  const b = subscriptionId === null ? null : await billingOf(env, subscriptionId);
  const state = b?.payment_state ?? "none";
  const plan = b?.paid_plan ?? null;
  if (!owner) return { state, plan };
  return {
    state, plan, renews_at: state === "canceled" ? null : (b?.current_period_end ?? null),
    can_manage: (b?.stripe_customer_id ?? null) !== null, configured: paymentsConfigured(env),
  };
}

/** The caller's own active subscription: only its owner pays for it. Throws a Refusal. */
async function ownSubscription(env: Env, row: AccountRow): Promise<{ id: string; plan: string }> {
  const sub = await env.DIRECTORY.prepare("SELECT id, plan FROM subscriptions WHERE user_id = ? AND status = 'active' ORDER BY created_at DESC LIMIT 1")
    .bind(row.user_id).first<{ id: string; plan: string }>();
  if (sub !== null) return sub;
  if (row.org_id !== null) throw new Refusal(403, "Only the workspace owner can manage payment.");
  throw new Refusal(404, "No active subscription found.");
}

/** The Stripe customer the account already has (from any of its subscriptions), or null. */
async function customerOf(env: Env, userId: string): Promise<string | null> {
  const found = await env.DIRECTORY.prepare(
    "SELECT b.stripe_customer_id AS id FROM stripe_billing b JOIN subscriptions s ON s.id = b.subscription_id"
    + " WHERE s.user_id = ? AND b.stripe_customer_id IS NOT NULL ORDER BY b.updated_at DESC LIMIT 1",
  ).bind(userId).first<{ id: string }>();
  return found?.id ?? null;
}

async function upsertIds(env: Env, subscriptionId: string, customerId: string): Promise<void> {
  await env.DIRECTORY.prepare(
    "INSERT INTO stripe_billing (subscription_id, stripe_customer_id, updated_at) VALUES (?, ?, ?)"
    + " ON CONFLICT (subscription_id) DO UPDATE SET stripe_customer_id = excluded.stripe_customer_id, updated_at = excluded.updated_at",
  ).bind(subscriptionId, customerId, Date.now()).run();
}

const stripeFailed = (): Response => detail(502, UNREACHABLE);

/** POST /billing/stripe/checkout: a Checkout Session paying for the caller's subscription. */
async function checkout(request: Request, env: Env): Promise<Response> {
  const row = await current(request, env);
  const body = await dictBody(request);
  if (body instanceof Response) return body;
  const plan = body["plan"];
  if (plan === undefined) return unprocessable(["body", "plan"], "Field required", "missing");
  if (typeof plan !== "string" || !(PAID_PLANS as readonly string[]).includes(plan)) {
    return unprocessable(["body", "plan"], "Input should be 'starter', 'growth' or 'enterprise'", "literal_error");
  }
  // Enterprise has no price: it is arranged with us, never paid for here.
  if (plan === "enterprise") return contactSales();
  const returnPath = body["return_path"] ?? DEFAULT_RETURN;
  if (typeof returnPath !== "string" || !RETURN_PATHS.includes(returnPath)) {
    return unprocessable(["body", "return_path"], `Input should be ${RETURN_PATHS.map((p) => `'${p}'`).join(" or ")}`, "literal_error");
  }
  const config = stripeConfig(env);
  const price = config?.prices[plan as PricedPlan] ?? null;
  if (config === null || config.webhookSecret === null || price === null) return detail(409, refusalFor(env));
  const sub = await ownSubscription(env, row);
  const billing = await billingOf(env, sub.id);
  if (billing !== null && PAID_STATES.has(billing.payment_state)) return detail(409, "Change your plan in the payment portal.");

  try {
    let customer = billing?.stripe_customer_id ?? await customerOf(env, row.user_id);
    if (customer === null) {
      const email = (await accountOf(env, row).profile(row.user_id))?.email;
      const made = await stripePost(config, "/customers", {
        ...(email === undefined ? {} : { email }), metadata: { subscription_id: sub.id },
      }, `customer-${sub.id}`);
      if (typeof made["id"] !== "string") return stripeFailed();
      customer = made["id"];
      log("billing_stripe_customer_created", { subscription_id: sub.id });
    }
    await upsertIds(env, sub.id, customer);
    const session = await stripePost(config, "/checkout/sessions", {
      mode: "subscription",
      customer,
      client_reference_id: sub.id,
      line_items: [{ price, quantity: 1 }],
      subscription_data: { metadata: { subscription_id: sub.id, plan } },
      metadata: { subscription_id: sub.id, plan },
      allow_promotion_codes: false,
      success_url: webUrl(env, returnPath, "?payment=success"),
      cancel_url: webUrl(env, returnPath, "?payment=cancelled"),
    }, `checkout-${crypto.randomUUID()}`);
    if (typeof session["url"] !== "string") return stripeFailed();
    log("billing_stripe_checkout_started", { subscription_id: sub.id, plan });
    return Response.json({ url: session["url"] }, { headers: { "Cache-Control": "no-store" } });
  } catch (err) {
    if (err instanceof StripeError) return stripeFailed();
    throw err;
  }
}

/** POST /billing/stripe/portal: Stripe's billing portal for the caller's customer. */
async function portal(request: Request, env: Env): Promise<Response> {
  const row = await current(request, env);
  const config = stripeConfig(env);
  if (config === null) return detail(409, refusalFor(env));
  const sub = await ownSubscription(env, row);
  const customer = (await billingOf(env, sub.id))?.stripe_customer_id ?? await customerOf(env, row.user_id);
  if (customer === null) return detail(409, "No payment has been set up for this workspace yet.");
  try {
    const session = await stripePost(config, "/billing_portal/sessions", {
      customer, return_url: webUrl(env, DEFAULT_RETURN, ""),
    }, `portal-${crypto.randomUUID()}`);
    if (typeof session["url"] !== "string") return stripeFailed();
    log("billing_stripe_portal_opened", { subscription_id: sub.id });
    return Response.json({ url: session["url"] }, { headers: { "Cache-Control": "no-store" } });
  } catch (err) {
    if (err instanceof StripeError) return stripeFailed();
    throw err;
  }
}

// --- The webhook ---------------------------------------------------------------------------

type Obj = Record<string, unknown>;
const obj = (v: unknown): Obj => (typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Obj) : {});
const str = (v: unknown): string | null => (typeof v === "string" && v !== "" ? v : null);
/** An id, whether Stripe sent it bare or expanded. */
const idOf = (v: unknown): string | null => str(v) ?? str(obj(v)["id"]);
const seconds = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v * 1000 : null);
const firstItem = (list: unknown): Obj => {
  const data = obj(list)["data"];
  return Array.isArray(data) ? obj(data[0]) : {};
};

/** What one event says about a payment; null for an event we don't act on. */
type Change = {
  ourId: string | null; customer: string | null; subscription: string | null;
  state?: PaymentState; plan?: PaidPlan | null; periodEnd?: number | null;
};

const SUBSCRIPTION_STATES: Readonly<Record<string, PaymentState>> = {
  active: "active", trialing: "active", past_due: "past_due", unpaid: "past_due", paused: "past_due",
  incomplete: "incomplete", incomplete_expired: "canceled", canceled: "canceled",
};

function changeOf(config: StripeConfig, type: string, o: Obj): Change | null {
  switch (type) {
    case "checkout.session.completed": {
      if (o["mode"] !== "subscription") return null;
      const paid = o["payment_status"] === "paid" || o["payment_status"] === "no_payment_required";
      const plan = str(obj(o["metadata"])["plan"]);
      return {
        ourId: str(o["client_reference_id"]) ?? str(obj(o["metadata"])["subscription_id"]),
        customer: idOf(o["customer"]), subscription: idOf(o["subscription"]),
        state: paid ? "active" : "incomplete",
        ...((PAID_PLANS as readonly string[]).includes(plan ?? "") ? { plan: plan as PaidPlan } : {}),
      };
    }
    case "customer.subscription.created":
    case "customer.subscription.updated":
    case "customer.subscription.deleted": {
      const item = firstItem(o["items"]);
      const state = type === "customer.subscription.deleted" ? "canceled" : (SUBSCRIPTION_STATES[str(o["status"]) ?? ""] ?? "incomplete");
      const plan = planOfPrice(config, idOf(obj(item)["price"]));
      return {
        ourId: str(obj(o["metadata"])["subscription_id"]), customer: idOf(o["customer"]), subscription: idOf(o["id"]),
        state, ...(plan === null ? {} : { plan }),
        // From 2025-03-31 the period is the item's; before, the subscription's.
        periodEnd: seconds(item["current_period_end"]) ?? seconds(o["current_period_end"]),
      };
    }
    case "invoice.paid":
    case "invoice.payment_failed": {
      const details = obj(obj(o["parent"])["subscription_details"]);
      const subscription = idOf(details["subscription"]) ?? idOf(o["subscription"]);
      if (subscription === null) return null; // not a subscription's invoice
      const period = obj(firstItem(o["lines"])["period"]);
      return {
        // From 2025-03-31 under parent.subscription_details; before, at the top.
        ourId: str(obj(details["metadata"])["subscription_id"]) ?? str(obj(obj(o["subscription_details"])["metadata"])["subscription_id"]),
        customer: idOf(o["customer"]), subscription,
        state: type === "invoice.paid" ? "active" : "past_due",
        ...(type === "invoice.paid" ? { periodEnd: seconds(period["end"]) } : {}),
      };
    }
    default:
      return null;
  }
}

/** The events that start (or carry on) a Stripe subscription: its id becomes the one we keep. */
const TAKES_OVER: ReadonlySet<string> = new Set(["checkout.session.completed", "customer.subscription.created", "customer.subscription.updated"]);

/** Our subscription the change is about: by the id we gave Stripe, else by Stripe's ids. */
async function subscriptionFor(env: Env, change: Change): Promise<{ id: string; user_id: string; plan: string; status: string } | null> {
  const select = "SELECT s.id, s.user_id, s.plan, s.status FROM subscriptions s";
  if (change.ourId !== null && UUID.test(change.ourId)) {
    const found = await env.DIRECTORY.prepare(`${select} WHERE s.id = ?`).bind(change.ourId).first<{ id: string; user_id: string; plan: string; status: string }>();
    if (found !== null) return found;
  }
  if (change.subscription !== null) {
    const found = await env.DIRECTORY.prepare(`${select} JOIN stripe_billing b ON b.subscription_id = s.id WHERE b.stripe_subscription_id = ?`)
      .bind(change.subscription).first<{ id: string; user_id: string; plan: string; status: string }>();
    if (found !== null) return found;
  }
  if (change.customer !== null) {
    return env.DIRECTORY.prepare(`${select} JOIN stripe_billing b ON b.subscription_id = s.id WHERE b.stripe_customer_id = ? ORDER BY b.updated_at DESC LIMIT 1`)
      .bind(change.customer).first();
  }
  return null;
}

/** POST /billing/stripe/webhook: Stripe's events, by its signature over the raw body. */
async function webhook(request: Request, env: Env): Promise<Response> {
  const config = stripeConfig(env);
  // Nothing to verify a signature with: refused like a bad one (never a 5xx for what a caller sends).
  if (config === null || config.webhookSecret === null) return new Response(null, { status: 400 });
  const raw = new Uint8Array(await request.arrayBuffer());
  const refused = () => new Response(null, { status: 400 });
  if (raw.length > MAX_WEBHOOK_BYTES) return refused();
  if (!await verifySignature(raw, request.headers.get("Stripe-Signature"), config.webhookSecret)) {
    log("billing_stripe_webhook_refused", {});
    return refused();
  }
  let event: Obj;
  try {
    event = obj(JSON.parse(new TextDecoder().decode(raw)));
  } catch {
    return refused();
  }
  const eventId = str(event["id"]);
  const type = str(event["type"]) ?? "";
  if (eventId === null) return refused();
  const received = () => Response.json({ received: true });
  if (await env.DIRECTORY.prepare("SELECT 1 FROM stripe_events WHERE id = ?").bind(eventId).first() !== null) return received();
  const record = env.DIRECTORY.prepare("INSERT INTO stripe_events (id, received_at) VALUES (?, ?) ON CONFLICT DO NOTHING").bind(eventId, Date.now());

  // A live event never applies in this phase; nor does one we don't handle.
  const change = event["livemode"] === true ? null : changeOf(config, type, obj(obj(event["data"])["object"]));
  if (change === null) {
    await record.run();
    if (event["livemode"] === true) log("billing_stripe_live_event_ignored", { type });
    return received();
  }
  const sub = await subscriptionFor(env, change);
  if (sub === null) {
    await record.run();
    log("billing_stripe_event_unmatched", { type });
    return received();
  }
  const before = await billingOf(env, sub.id);
  const at = seconds(event["created"]) ?? Date.now();
  // An event older than the newest applied fills in ids only.
  const fresh = before?.stripe_event_at == null || at >= before.stripe_event_at;
  const next = {
    customer: before?.stripe_customer_id ?? change.customer,
    subscription: before?.stripe_subscription_id ?? change.subscription,
    state: fresh && change.state !== undefined ? change.state : (before?.payment_state ?? "none"),
    plan: fresh && change.plan !== undefined ? change.plan : (before?.paid_plan ?? null),
    periodEnd: fresh && change.periodEnd !== undefined && change.periodEnd !== null ? change.periodEnd : (before?.current_period_end ?? null),
    eventAt: fresh ? at : (before.stripe_event_at ?? at),
  };
  // A new Stripe subscription for the same one of ours (paid again after a cancel) takes over.
  if (fresh && change.subscription !== null && TAKES_OVER.has(type)) next.subscription = change.subscription;
  if (fresh && change.customer !== null) next.customer = change.customer;

  const writes = [
    record,
    env.DIRECTORY.prepare(
      "INSERT INTO stripe_billing (subscription_id, stripe_customer_id, stripe_subscription_id, payment_state, paid_plan, current_period_end, stripe_event_at, updated_at)"
      + " VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (subscription_id) DO UPDATE SET stripe_customer_id = excluded.stripe_customer_id,"
      + " stripe_subscription_id = excluded.stripe_subscription_id, payment_state = excluded.payment_state, paid_plan = excluded.paid_plan,"
      + " current_period_end = excluded.current_period_end, stripe_event_at = excluded.stripe_event_at, updated_at = excluded.updated_at",
    ).bind(sub.id, next.customer, next.subscription, next.state, next.plan, next.periodEnd, next.eventAt, Date.now()),
  ];
  // What is paid for is the plan: the workspace follows a paid plan the portal or checkout changed.
  const planMoves = PAID_STATES.has(next.state) && next.plan !== null && next.plan !== sub.plan && sub.status === "active";
  if (planMoves) {
    writes.push(
      env.DIRECTORY.prepare("UPDATE subscriptions SET plan = ?, activated_at = ? WHERE id = ?").bind(next.plan, Date.now(), sub.id),
      env.DIRECTORY.prepare("UPDATE org_index SET plan = ? WHERE owner_user_id = ?").bind(next.plan, sub.user_id),
    );
  }
  await env.DIRECTORY.batch(writes);
  const from = before?.payment_state ?? "none";
  if (from !== next.state) log("billing_payment_state_changed", { subscription_id: sub.id, from, to: next.state, event_type: type });
  if (planMoves && next.plan !== null) log("billing_paid_plan_changed", { subscription_id: sub.id, plan: next.plan });
  return received();
}

export const PAYMENT_ROUTES: Readonly<Record<string, (request: Request, env: Env) => Promise<Response>>> = {
  "POST /billing/stripe/checkout": checkout,
  "POST /billing/stripe/portal": portal,
  "POST /billing/stripe/webhook": webhook,
};
