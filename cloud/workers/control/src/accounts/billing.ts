// /billing/* (server/src/routers/billing.py), GET /auth/me and DELETE /auth/account
// (routers/auth.py), on the directory, AccountDO and OrgDO (implementation plan P7.4).
// Subscriptions are D1's (0003_subscriptions.sql); confirming one runs Provision.

import {
  type AccountRow, accountByIndex, emailIndex, indexAccount, type Jurisdiction, normalizeEmail, orgById,
} from "../directory.ts";
import { deleteSelf, Refusal, restoreOnLogin, workspaceOf } from "../lifecycle.ts";
import { log } from "../log.ts";
import { provisionAndWait } from "../provision.ts";
import { issueAccess } from "../tokens.ts";
import { betaAllows, betaRefusal } from "./beta.ts";
import { accountOf, current, detail, dictBody, nameChanged, nameField, unprocessable } from "./common.ts";
import { billingOf, PAID_STATES, PAYMENT_ROUTES, paymentStatus } from "./payments.ts";
import { contactSales, limitsOf, overLimits, PLANS, planLimitRefusal, type Usage } from "./plan-limits.ts";
import { MAX_PASSWORD_LENGTH } from "./routes.ts";
import { clearingCookie } from "./web-session.ts";

const INVALID_CREDENTIALS = "Invalid credentials";
const NEW_ACCOUNT_JURISDICTION: Jurisdiction = "default";
const EMAIL = /^[^\s@"(),:;<>[\\\]]+@[^\s@"(),:;<>[\\\]]+\.[^\s@"(),:;<>[\\\].]+$/;

type Body = Record<string, unknown>;
type Sub = { id: string; user_id: string; plan: string; plan_type: string; status: string };

const ROUTES: Readonly<Record<string, (request: Request, env: Env) => Promise<Response>>> = {
  "POST /billing/checkout": checkout,
  "POST /billing/subscribe": subscribe,
  "POST /billing/confirm": confirm,
  "POST /billing/change-plan": changePlan,
  "GET /billing/status": status,
  "GET /auth/me": me,
  "PATCH /auth/me": updateMe,
  "DELETE /auth/account": deleteAccount,
  // Beta: paying with Stripe (test mode), optional on top of the above (payments.ts).
  ...PAYMENT_ROUTES,
};

export function isBillingRoute(method: string, path: string): boolean {
  return Object.hasOwn(ROUTES, `${method} ${path}`);
}

export async function handleBilling(request: Request, env: Env): Promise<Response> {
  const key = `${request.method} ${new URL(request.url).pathname}`;
  const route = ROUTES[key];
  if (route === undefined) return detail(404, "Not Found");
  let response: Response;
  try {
    response = await route(request, env);
  } catch (err) {
    if (!(err instanceof Refusal)) throw err;
    response = detail(err.status, err.detail);
  }
  // A deleted account's website session ends with it.
  return key === "DELETE /auth/account" && response.ok ? clearingCookie(request, response) : response;
}

/** A plan, as pydantic's Literal judges it; plan_type, if sent, must be "cloud". */
function planOf(body: Body): string | Response {
  const plan = body["plan"];
  if (plan === undefined) return unprocessable(["body", "plan"], "Field required", "missing");
  if (typeof plan !== "string" || !(PLANS as readonly string[]).includes(plan)) {
    return unprocessable(["body", "plan"], "Input should be 'starter', 'growth' or 'enterprise'", "literal_error");
  }
  const type = body["plan_type"];
  if (type !== undefined && type !== "cloud") return unprocessable(["body", "plan_type"], "Input should be 'cloud'", "literal_error");
  return plan;
}

/** _check_not_in_another_workspace: a member of a workspace they don't own can't start one. */
async function notInAnother(env: Env, row: AccountRow): Promise<void> {
  if (row.org_id === null) return;
  const org = await orgById(env.DIRECTORY, row.org_id);
  if (org?.owner_user_id !== row.user_id) {
    throw new Refusal(409, "This account already belongs to another workspace, so it cannot start its own.");
  }
}

/** _check_no_active_subscription. */
async function noActive(env: Env, userId: string): Promise<void> {
  const active = await env.DIRECTORY.prepare("SELECT 1 FROM subscriptions WHERE user_id = ? AND status = 'active'").bind(userId).first();
  if (active !== null) throw new Refusal(409, "An active subscription already exists for this account.");
}

async function pending(env: Env, userId: string, plan: string): Promise<string> {
  const id = crypto.randomUUID();
  await env.DIRECTORY.prepare("INSERT INTO subscriptions (id, user_id, plan, plan_type, status, created_at) VALUES (?, ?, ?, 'cloud', 'pending', ?)")
    .bind(id, userId, plan, Date.now()).run();
  return id;
}

async function accessFor(env: Env, row: AccountRow, email: string): Promise<string> {
  const epoch = (await accountOf(env, row).epoch(row.user_id)) ?? 0;
  return issueAccess(env, { userId: row.user_id, email, orgId: await workspaceOf(env, row), jurisdiction: row.jurisdiction, epoch });
}

/** POST /billing/checkout: sign up or sign in by password, and open a pending subscription. */
async function checkout(request: Request, env: Env): Promise<Response> {
  const body = await dictBody(request);
  if (body instanceof Response) return body;
  const rawEmail = body["email"];
  const password = body["password"];
  if (rawEmail === undefined) return unprocessable(["body", "email"], "Field required", "missing");
  if (typeof rawEmail !== "string" || rawEmail.length > 254 || !EMAIL.test(rawEmail)) return unprocessable(["body", "email"], "value is not a valid email address", "value_error");
  if (password === undefined) return unprocessable(["body", "password"], "Field required", "missing");
  if (typeof password !== "string") return unprocessable(["body", "password"], "Input should be a valid string", "string_type");
  if (password.length < 8) return unprocessable(["body", "password"], "String should have at least 8 characters", "string_too_short");
  if (password.length > MAX_PASSWORD_LENGTH) return unprocessable(["body", "password"], `String should have at most ${String(MAX_PASSWORD_LENGTH)} characters`, "string_too_long");
  const plan = planOf(body);
  if (plan instanceof Response) return plan;
  // Enterprise is arranged with us (infra/README.md): never a self-serve sign-up.
  if (plan === "enterprise") return contactSales();

  const email = normalizeEmail(rawEmail);
  // The closed beta: refused before anything is looked up, created or checked.
  if (!betaAllows(env, email)) return betaRefusal();
  const bidx = await emailIndex(env, email);
  let row = await accountByIndex(env.DIRECTORY, bidx);
  if (row !== null) {
    const stub = accountOf(env, row);
    const profile = await stub.profile(row.user_id);
    if (profile === null) return detail(401, INVALID_CREDENTIALS);
    if (!profile.hasPassword) return detail(409, "This email uses social login. Sign in with Google.");
    if (!(await stub.login(row.user_id, password)).ok) return detail(401, INVALID_CREDENTIALS);
    // Verifying the password is a sign-in: it cancels a pending deletion.
    await restoreOnLogin(env, row, profile);
  } else {
    const fresh: AccountRow = { user_id: crypto.randomUUID(), jurisdiction: NEW_ACCOUNT_JURISDICTION, org_id: null, status: "active" };
    await accountOf(env, fresh).create(fresh.user_id, { email, emailBidx: bidx, password, provider: "password" });
    if (!await indexAccount(env.DIRECTORY, { bidx, userId: fresh.user_id, jurisdiction: fresh.jurisdiction })) {
      await accountOf(env, fresh).purge(fresh.user_id);
      return detail(409, "Email already registered");
    }
    row = fresh;
    log("billing_account_created", {});
  }
  await notInAnother(env, row);
  await noActive(env, row.user_id);
  const id = await pending(env, row.user_id, plan);
  return Response.json({ subscription_id: id, token: await accessFor(env, row, email), subject: email }, { status: 201 });
}

/** POST /billing/subscribe: a pending subscription for the signed-in account. */
async function subscribe(request: Request, env: Env): Promise<Response> {
  const row = await current(request, env);
  const body = await dictBody(request);
  if (body instanceof Response) return body;
  const plan = planOf(body);
  if (plan instanceof Response) return plan;
  // Enterprise is arranged with us (infra/README.md): never a self-serve sign-up.
  if (plan === "enterprise") return contactSales();
  await notInAnother(env, row);
  await noActive(env, row.user_id);
  const id = await pending(env, row.user_id, plan);
  const email = (await accountOf(env, row).profile(row.user_id))?.email ?? "";
  return Response.json({ subscription_id: id, token: await accessFor(env, row, email), subject: email }, { status: 201 });
}

/** POST /billing/confirm: activate the subscription and provision the workspace. */
async function confirm(request: Request, env: Env): Promise<Response> {
  const row = await current(request, env);
  const body = await dictBody(request);
  if (body instanceof Response) return body;
  const subId = body["subscription_id"];
  if (subId === undefined) return unprocessable(["body", "subscription_id"], "Field required", "missing");
  if (typeof subId !== "string") return unprocessable(["body", "subscription_id"], "Input should be a valid string", "string_type");
  for (const k of ["payment_reference", "company_name"]) {
    const v = body[k];
    if (v !== undefined && v !== null && typeof v !== "string") return unprocessable(["body", k], "Input should be a valid string", "string_type");
  }
  const sub = await env.DIRECTORY.prepare("SELECT id, user_id, plan, plan_type, status FROM subscriptions WHERE id = ?").bind(subId).first<Sub>();
  if (sub === null) return detail(404, "Subscription not found.");
  if (sub.user_id !== row.user_id) {
    log("billing_confirm_not_theirs", {});
    return detail(403, "Subscription does not belong to this account.");
  }
  // A confirm retried after its 503 finds the subscription active and the account in no
  // workspace yet: it waits on the same Provision again. Once the workspace exists, it is a 409.
  const retried = sub.status === "active" && row.org_id === null;
  if (sub.status !== "pending" && !retried) return detail(409, `Subscription is already ${sub.status}.`);
  await env.DIRECTORY.prepare("UPDATE subscriptions SET status = 'active', activated_at = ?, payment_reference = ? WHERE id = ? AND status = 'pending'")
    .bind(Date.now(), typeof body["payment_reference"] === "string" ? body["payment_reference"] : null, sub.id).run();
  const orgId = await provisionAndWait(env, {
    subscriptionId: sub.id, userId: row.user_id, plan: sub.plan,
    companyName: typeof body["company_name"] === "string" ? body["company_name"] : null,
  });
  if (orgId === null) return Response.json({ detail: "The workspace is still being created; try again in a moment." }, { status: 503, headers: { "Retry-After": "5" } });
  const email = (await accountOf(env, row).profile(row.user_id))?.email ?? "";
  log("billing_subscription_activated", { plan: sub.plan });
  return Response.json({ token: await accessFor(env, { ...row, org_id: orgId }, email), subject: email, role: "admin", plan: sub.plan });
}

/**
 * POST /billing/change-plan: another tier for the active subscription. Enterprise is never
 * self-serve (we set it: infra/README.md); a plan whose limits the workspace is already over
 * is refused, naming what to remove first.
 */
async function changePlan(request: Request, env: Env): Promise<Response> {
  const row = await current(request, env);
  const body = await dictBody(request);
  if (body instanceof Response) return body;
  const plan = planOf(body);
  if (plan instanceof Response) return plan;
  if (plan === "enterprise") return contactSales();
  const sub = await env.DIRECTORY.prepare("SELECT id FROM subscriptions WHERE user_id = ? AND status = 'active' ORDER BY created_at DESC LIMIT 1")
    .bind(row.user_id).first<{ id: string }>();
  if (sub === null) return detail(404, "No active subscription found.");
  // A plan being paid for (Stripe) changes in the payment portal only, so the two never disagree.
  if (PAID_STATES.has((await billingOf(env, sub.id))?.payment_state ?? "none")) return detail(409, "Change your plan in the payment portal.");
  // Only what is there now is compared: a person or computer added a moment later is the
  // add's to refuse, under whichever plan it then finds.
  const owned = await env.DIRECTORY.prepare("SELECT org_id FROM org_index WHERE owner_user_id = ?").bind(row.user_id).first<{ org_id: string }>();
  if (owned !== null) {
    const usage = await usageOf(env, owned.org_id, row.user_id);
    const over = usage === null ? null : overLimits(usage, limitsOf(plan));
    if (over !== null) return planLimitRefusal(over.kind, over.n);
  }
  await env.DIRECTORY.batch([
    env.DIRECTORY.prepare("UPDATE subscriptions SET plan = ?, activated_at = ? WHERE id = ?").bind(plan, Date.now(), sub.id),
    env.DIRECTORY.prepare("UPDATE org_index SET plan = ? WHERE owner_user_id = ?").bind(plan, row.user_id),
  ]);
  const email = (await accountOf(env, row).profile(row.user_id))?.email ?? "";
  return Response.json({ token: await accessFor(env, row, email), subject: email, role: "admin", plan });
}

/**
 * GET /billing/status: the account's own subscription, else its workspace owner's active one;
 * with its payment (Stripe): all of it for the subscription's owner, its state and plan for a
 * member. Also the plan's `limits` (null: unlimited, and none without a plan), and for the
 * workspace's owner and admins its `usage` against them.
 */
async function status(request: Request, env: Env): Promise<Response> {
  const row = await current(request, env);
  type Row = { id: string; plan: string; plan_type: string; status: string };
  let sub = await env.DIRECTORY.prepare("SELECT id, plan, plan_type, status FROM subscriptions WHERE user_id = ? ORDER BY created_at DESC LIMIT 1")
    .bind(row.user_id).first<Row>();
  const own = sub !== null;
  if (sub === null && row.org_id !== null) {
    sub = await env.DIRECTORY.prepare(
      "SELECT s.id, s.plan, s.plan_type, s.status FROM org_index o JOIN subscriptions s ON s.user_id = o.owner_user_id"
      + " WHERE o.org_id = ? AND s.status = 'active' ORDER BY s.created_at DESC LIMIT 1",
    ).bind(row.org_id).first<Row>();
  }
  const payment = await paymentStatus(env, sub?.id ?? null, own || sub === null);
  const plan = sub !== null && sub.status !== "none" ? sub.plan : null;
  const usage = row.org_id === null ? null : await usageOf(env, row.org_id, row.user_id);
  const limits = limitsOf(plan);
  const counts = {
    limits: { people: limits.people, computers: limits.computers, per_person: limits.perPerson, servers: limits.servers },
    ...(usage === null ? {} : { usage: { people: usage.people, computers: usage.computers, servers: usage.servers } }),
  };
  if (sub === null) return Response.json({ status: "none", plan: null, plan_type: "cloud", payment, ...counts });
  return Response.json({ status: sub.status, plan, plan_type: sub.plan_type, payment, ...counts });
}

/** The workspace's usage for its owner or an admin; null for anyone else, or if it can't be read now (status still answers). */
async function usageOf(env: Env, orgId: string, userId: string): Promise<Usage | null> {
  try {
    return await env.ORG.getByName(`org:${orgId}`).usageFor(orgId, userId);
  } catch {
    log("billing_usage_unavailable", { org_id: orgId });
    return null;
  }
}

/** GET /auth/me: the account's workspace role and its one membership. */
async function me(request: Request, env: Env): Promise<Response> {
  const row = await current(request, env);
  const profile = await accountOf(env, row).profile(row.user_id);
  if (profile === null) return detail(401, "Token has been revoked");
  const orgId = await workspaceOf(env, row);
  const org = orgId === null ? null : await orgById(env.DIRECTORY, orgId);
  const isOwner = org?.owner_user_id === row.user_id;
  const membership = orgId === null ? null : await env.ORG.getByName(`org:${orgId}`).membership(orgId, row.user_id);
  const memberships = membership === null || orgId === null ? [] : [{ orchestrator_id: orgId, role: membership.role, clearance: membership.clearance }];
  if (membership === null || orgId === null) {
    const active = await env.DIRECTORY.prepare("SELECT 1 FROM subscriptions WHERE user_id = ? AND status = 'active' LIMIT 1").bind(row.user_id).first();
    return Response.json({
      email: profile.email, name: profile.name, orchestrator_id: null, role: isOwner || active !== null ? "admin" : "user",
      clearance: "A", is_owner: isOwner, memberships,
    });
  }
  return Response.json({
    email: profile.email, name: profile.name, orchestrator_id: orgId, role: membership.role, clearance: membership.clearance,
    is_owner: isOwner, memberships,
  });
}

/**
 * PATCH /auth/me {name}: the caller's own name, and only theirs (nobody sets another's). It is
 * sealed in their account and copied, sealed, to their workspace's lists; never logged.
 * Answers as GET /auth/me does, with the new name.
 */
async function updateMe(request: Request, env: Env): Promise<Response> {
  const row = await current(request, env);
  const body = await dictBody(request);
  if (body instanceof Response) return body;
  const name = nameField(body, true);
  if (name instanceof Response) return name;
  await accountOf(env, row).setName(row.user_id, name ?? "");
  await nameChanged(env, row, name);
  log("account_name_changed", {});
  return me(request, env);
}

/** DELETE /auth/account: schedule the caller's own account (and, for an owner, the workspace) for deletion. */
async function deleteAccount(request: Request, env: Env): Promise<Response> {
  const row = await current(request, env);
  const profile = await accountOf(env, row).profile(row.user_id);
  if (profile === null) return detail(401, "Token has been revoked");
  await deleteSelf(env, row, profile);
  return new Response(null, { status: 204 });
}
