#!/usr/bin/env node
// Stripe, TEST MODE only: the products and monthly prices the control Worker's checkout sells
// (STRIPE_PRICE_STARTER / _GROWTH), the billing portal's settings, and, if asked, the webhook
// endpoint. Node 22+, no dependencies. Safe to run again: prices are found by their lookup_key,
// products by their fixed id. Enterprise has no price (it is arranged with us): any active
// price it had is archived, and nothing sells it.
//
// Stripe prices are immutable: when the price under a lookup_key has another amount (the old
// placeholders were $10 / $30 / $90), a new price is made that takes the lookup_key over
// (transfer_lookup_key) and every other active price of that product is archived. Run again,
// it finds the new one and changes nothing.
//
//   STRIPE_SECRET_KEY=sk_test_... node cloud/scripts/stripe-test-setup.mjs
//   STRIPE_SECRET_KEY=sk_test_... node cloud/scripts/stripe-test-setup.mjs \
//       --webhook https://api-staging.example.com/billing/stripe/webhook --out ./whsec.txt [--replace]
//
// Per workspace per month, USD: Starter $20, Growth $50 (the limits that come with them are
// cloud/workers/control/src/accounts/plan-limits.ts). Prints the two price ids, never the key. With --webhook it makes the endpoint for the events
// control handles and writes its signing secret ONLY to --out (mode 0600, never printed); an
// endpoint for that URL already there is left alone unless --replace (Stripe shows a secret only
// when it makes the endpoint).

/* global console, process, URLSearchParams, fetch, AbortSignal */

import { chmodSync, existsSync, writeFileSync } from "node:fs";

/** Keep in step with STRIPE_API_VERSION in cloud/workers/control/src/stripe.ts. */
const API_VERSION = "2025-09-30.clover";
const API = "https://api.stripe.com/v1";

const PLANS = [
  { plan: "starter", name: "TiDani Starter", amount: 2000 },
  { plan: "growth", name: "TiDani Growth", amount: 5000 },
];
/** Contact us: no price. */
const UNPRICED = ["enterprise"];
const lookupKeyOf = (plan) => `tidani_${plan}_monthly_test`;
const EVENTS = [
  "checkout.session.completed",
  "customer.subscription.created", "customer.subscription.updated", "customer.subscription.deleted",
  "invoice.paid", "invoice.payment_failed",
];

function fail(message) {
  console.error(`stripe-test-setup: ${message}`);
  process.exit(1);
}

const key = (process.env.STRIPE_SECRET_KEY ?? "").trim();
if (!key.startsWith("sk_test_")) fail("STRIPE_SECRET_KEY must be a TEST-mode secret key (sk_test_...). Live mode is out of scope; nothing was done.");

const args = process.argv.slice(2);
const option = (name) => {
  const at = args.indexOf(name);
  if (at === -1) return null;
  const v = args[at + 1];
  if (v === undefined || v.startsWith("--")) fail(`${name} needs a value`);
  return v;
};
const webhookUrl = option("--webhook");
const out = option("--out");
const replace = args.includes("--replace");
if ((webhookUrl === null) !== (out === null)) fail("--webhook and --out go together");
if (webhookUrl !== null && !/^https:\/\/[^/]+\/billing\/stripe\/webhook$/.test(webhookUrl)) {
  fail("--webhook must be https://<api host>/billing/stripe/webhook");
}
// Before Stripe makes anything: its secret must have somewhere new to go.
if (out !== null && existsSync(out)) fail(`${out} exists already: choose another --out (nothing done)`);

/** Stripe's form encoding: nested keys in brackets, arrays by index. */
function form(params, into = new URLSearchParams(), prefix = "") {
  for (const [k, v] of Object.entries(params)) {
    if (v === undefined) continue;
    const name = prefix === "" ? k : `${prefix}[${k}]`;
    if (Array.isArray(v)) v.forEach((item, i) => (typeof item === "object" ? form(item, into, `${name}[${i}]`) : into.append(`${name}[${i}]`, String(item))));
    else if (typeof v === "object" && v !== null) form(v, into, name);
    else into.append(name, String(v));
  }
  return into;
}

async function stripe(method, path, params = {}, idempotencyKey) {
  const query = method === "GET" ? `?${form(params).toString()}` : "";
  const response = await fetch(`${API}${path}${query}`, {
    method,
    headers: {
      Authorization: `Bearer ${key}`,
      "Stripe-Version": API_VERSION,
      ...(method === "GET" ? {} : { "Content-Type": "application/x-www-form-urlencoded" }),
      ...(idempotencyKey === undefined ? {} : { "Idempotency-Key": idempotencyKey }),
    },
    body: method === "GET" || method === "DELETE" ? undefined : form(params).toString(),
    signal: AbortSignal.timeout(20_000),
  });
  const body = await response.json().catch(() => ({}));
  if (!response.ok) {
    // The error's type and code only: its message can echo what was sent.
    const err = new Error(`${method} ${path}: HTTP ${response.status} ${body?.error?.type ?? ""} ${body?.error?.code ?? ""}`.trim());
    err.status = response.status;
    err.code = body?.error?.code;
    throw err;
  }
  if (body.livemode === true) fail(`${path} answered in live mode: refusing to go on`);
  return body;
}

async function product(p) {
  const id = `tidani_${p.plan}_test`;
  try {
    return await stripe("GET", `/products/${id}`);
  } catch (err) {
    if (err.status !== 404) throw err;
  }
  return stripe("POST", "/products", {
    id, name: p.name, description: "TEST MODE placeholder", metadata: { tidani_plan: p.plan },
  }, `tidani-product-${p.plan}-v1`);
}

const productIdOf = (plan) => `tidani_${plan}_test`;

/** The active price under the plan's lookup_key, or undefined. */
async function priceByLookupKey(plan) {
  const found = await stripe("GET", "/prices", { "lookup_keys[]": lookupKeyOf(plan), active: true, limit: 1 });
  return Array.isArray(found.data) ? found.data[0] : undefined;
}

/** Archive every active price of `productId` but `keep` (none: all of them). Returns their ids. */
async function archiveOthers(productId, keep) {
  const archived = [];
  for (;;) {
    let list;
    try {
      list = await stripe("GET", "/prices", { product: productId, active: true, limit: 100 });
    } catch (err) {
      // No such product: nothing to archive (Stripe answers 404 or 400 resource_missing).
      if (err.status === 404 || err.code === "resource_missing") return archived;
      throw err;
    }
    const others = (list.data ?? []).filter((pr) => pr.id !== keep);
    if (others.length === 0) return archived;
    for (const pr of others) {
      await stripe("POST", `/prices/${pr.id}`, { active: false });
      archived.push(pr.id);
    }
    if (list.has_more !== true) return archived;
  }
}

const matches = (pr, p) => pr.unit_amount === p.amount && pr.currency === "usd" && pr.recurring?.interval === "month"
  && (pr.recurring?.interval_count ?? 1) === 1 && pr.product === productIdOf(p.plan);

/** The plan's price at its amount: the one there if it matches, else a new one that takes the lookup_key over. */
async function price(p) {
  const current = await priceByLookupKey(p.plan);
  let pr = current;
  if (current === undefined || !matches(current, p)) {
    const prod = await product(p);
    pr = await stripe("POST", "/prices", {
      product: prod.id, currency: "usd", unit_amount: p.amount, recurring: { interval: "month" },
      lookup_key: lookupKeyOf(p.plan), transfer_lookup_key: true,
      nickname: `${p.name} monthly`, metadata: { tidani_plan: p.plan },
    }, `tidani-price-${p.plan}-${p.amount}-v2`);
  }
  // The old amount (and anything else left active on the product) can't be sold any more.
  const archived = await archiveOthers(productIdOf(p.plan), pr.id);
  if (current !== undefined && current.id !== pr.id && !archived.includes(current.id)) {
    await stripe("POST", `/prices/${current.id}`, { active: false });
    archived.push(current.id);
  }
  return { pr, archived };
}

/** A plan with no price: whatever price it had is archived. */
async function unpriced(plan) {
  const archived = await archiveOthers(productIdOf(plan), null);
  const stray = await priceByLookupKey(plan);
  if (stray !== undefined) {
    await stripe("POST", `/prices/${stray.id}`, { active: false });
    archived.push(stray.id);
  }
  return archived;
}

/** The portal: update the card, see invoices, cancel at the period's end; never switch plans. */
async function portal() {
  const configs = await stripe("GET", "/billing_portal/configurations", { is_default: true, limit: 1 });
  const current = Array.isArray(configs.data) ? configs.data[0] : undefined;
  const features = {
    payment_method_update: { enabled: true },
    invoice_history: { enabled: true },
    subscription_cancel: { enabled: true, mode: "at_period_end" },
    subscription_update: { enabled: false },
  };
  if (current === undefined) {
    // None yet (the dashboard's Save makes one too): make the default one here, in test mode.
    const made = await stripe("POST", "/billing_portal/configurations", {
      business_profile: { headline: "Manage your TiDani payment" },
      features,
    });
    return `made configuration ${made.id}: card updates, invoices, cancel at period end; no plan switching`;
  }
  await stripe("POST", `/billing_portal/configurations/${current.id}`, { features });
  return `default configuration ${current.id}: card updates, invoices, cancel at period end; no plan switching`;
}

async function webhook() {
  const list = await stripe("GET", "/webhook_endpoints", { limit: 100 });
  const existing = (list.data ?? []).filter((e) => e.url === webhookUrl);
  if (existing.length > 0 && !replace) {
    return `an endpoint for ${webhookUrl} exists already (${existing.map((e) => e.id).join(", ")}); its secret can't be read back. Re-run with --replace to make a new one.`;
  }
  for (const e of existing) await stripe("DELETE", `/webhook_endpoints/${e.id}`);
  const made = await stripe("POST", "/webhook_endpoints", {
    url: webhookUrl, enabled_events: EVENTS, api_version: API_VERSION, description: "TiDani control (test mode)",
  });
  if (typeof made.secret !== "string") fail("Stripe made the endpoint but sent no secret");
  // Only the file gets the secret; created owner-only, and refusing to overwrite another file.
  writeFileSync(out, `${made.secret}\n`, { mode: 0o600, flag: "wx" });
  chmodSync(out, 0o600);
  return `endpoint ${made.id} for ${webhookUrl}; signing secret written to ${out} (mode 0600)`;
}

try {
  console.log("Stripe TEST MODE setup: Starter $20, Growth $50 a month per workspace; Enterprise: contact us (no price)");
  for (const p of PLANS) {
    const { pr, archived } = await price(p);
    console.log(`STRIPE_PRICE_${p.plan.toUpperCase()}=${pr.id}   (${p.name}, ${pr.unit_amount} ${pr.currency}/${pr.recurring?.interval})`
      + (archived.length > 0 ? `   archived: ${archived.join(", ")}` : ""));
  }
  for (const plan of UNPRICED) {
    const archived = await unpriced(plan);
    console.log(`${plan}: no price (contact us)${archived.length > 0 ? `; archived: ${archived.join(", ")}` : ""}`);
  }
  console.log(`portal: ${await portal()}`);
  if (webhookUrl !== null) console.log(`webhook: ${await webhook()}`);
} catch (err) {
  if (err?.code === "EEXIST") fail(`${out} exists already: choose another --out (nothing overwritten)`);
  fail(err instanceof Error ? err.message : String(err));
}
