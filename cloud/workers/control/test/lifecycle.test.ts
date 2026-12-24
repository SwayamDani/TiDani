// P7.4: billing and Provision, /auth/me, deleting accounts and workspaces (the Workflows,
// through to the purge), restore on login, and the reconciler.

import { keysFromJwks, verifyAccessToken } from "@swarm/crypto";
import { introspectWorkflow } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { accountById, accountByIndex, emailIndex, orgById } from "../src/directory.ts";
import { deleteAccount, deleteWorkspace, type LifeStep, purgeDate, reconcile } from "../src/lifecycle.ts";
import type { Mail } from "../src/mail.ts";
import { PLATFORM_NAME } from "../src/platform.ts";
import { NATIVE_FLAGS } from "../src/provision.ts";
import { forgetSigner } from "../src/tokens.ts";

let mails: Mail[] = [];
beforeEach(() => {
  mails = [];
  vi.spyOn(env.EMAIL, "send").mockImplementation((m: unknown) => {
    mails.push(m as Mail);
    return Promise.resolve({} as QueueSendResponse);
  });
});
afterEach(() => {
  vi.restoreAllMocks();
  forgetSigner();
});

type Json = Record<string, unknown>;

async function http(method: string, path: string, body?: unknown, headers: Record<string, string> = {}): Promise<{ status: number; json: Json }> {
  const init: RequestInit = { method, headers: { "Content-Type": "application/json", ...headers } };
  if (body !== undefined) init.body = JSON.stringify(body);
  const r = await exports.default.fetch(`https://control.internal${path}`, init);
  const text = await r.text();
  return { status: r.status, json: text === "" ? {} : JSON.parse(text) as Json };
}

const fresh = (tag: string) => `${tag}-${crypto.randomUUID().slice(0, 8)}@example.com`;

async function claimsOf(token: unknown) {
  const jwks = await env.PLATFORM.getByName(PLATFORM_NAME).jwks();
  return verifyAccessToken(String(token), { keys: await keysFromJwks(jwks), issuer: env.AUTH_ISSUER });
}

/** As the gateway names the bearer of `token`; the org is the directory's (workspace_of). */
async function as(token: unknown): Promise<Record<string, string>> {
  const c = await claimsOf(token);
  const row = await accountById(env.DIRECTORY, c.sub);
  return { "X-Swarm-User": c.sub, "X-Swarm-Org": row?.org_id ?? "", "X-Swarm-Email": c.email, "X-Swarm-Epoch": String(c.epoch) };
}

/** Checkout and confirm: an owner with a workspace born on its objects. */
async function signUp(company = "Acme") {
  const email = fresh("owner");
  const checkout = await http("POST", "/billing/checkout", { email, password: "correct horse", plan: "growth" });
  expect(checkout.status).toBe(201);
  const confirm = await http("POST", "/billing/confirm", { subscription_id: checkout.json["subscription_id"], company_name: company }, await as(checkout.json["token"]));
  expect(confirm.status).toBe(200);
  const claims = await claimsOf(confirm.json["token"]);
  return { email, userId: claims.sub, orgId: claims.org ?? "", token: String(confirm.json["token"]), subscription: String(checkout.json["subscription_id"]) };
}

/** Invite and accept: a member of `owner`'s workspace, signed in. */
async function member(owner: Awaited<ReturnType<typeof signUp>>, role = "user") {
  const email = fresh("member");
  expect((await http("POST", "/relay/workspace-users/add", { email, role }, await as(owner.token))).status).toBe(200);
  const invite = mails.filter((m) => m.kind === "invite" && m.to === email).at(-1);
  if (invite?.kind !== "invite") throw new Error("no invite");
  const accepted = await http("POST", "/auth/accept-invite", { token: new URL(invite.joinUrl).searchParams.get("token"), password: "correct horse" });
  const claims = await claimsOf(accepted.json["token"]);
  return { email, userId: claims.sub, token: String(accepted.json["token"]) };
}

/** A step that runs everything at once, recording what it did; `at` hooks a sleep by name. */
function steps(at: Record<string, () => Promise<void>> = {}): LifeStep & { names: string[] } {
  const names: string[] = [];
  return {
    names,
    do: (name, fn) => {
      names.push(name);
      return fn();
    },
    sleepUntil: async (name) => {
      names.push(name);
      await at[name]?.();
    },
  };
}

describe("billing and Provision", () => {
  it("makes the workspace on its objects, seats the owner, and says so in /auth/me", async () => {
    const owner = await signUp("Initech");
    expect(owner.orgId).toMatch(/^[0-9a-f-]{36}$/);
    const org = await orgById(env.DIRECTORY, owner.orgId);
    expect(org).toMatchObject({ owner_user_id: owner.userId, status: "active", plan: "growth", jurisdiction: "default" });
    expect((await env.DIRECTORY.prepare("SELECT flags FROM org_index WHERE org_id = ?").bind(owner.orgId).first<{ flags: string }>())?.flags).toBe(NATIVE_FLAGS);
    expect((await accountById(env.DIRECTORY, owner.userId))?.org_id).toBe(owner.orgId);
    expect(await env.ORG.getByName(`org:${owner.orgId}`).about(owner.orgId)).toEqual({ name: "Initech", ownerUserId: owner.userId });

    const me = await http("GET", "/auth/me", undefined, await as(owner.token));
    expect(me.json).toEqual({
      email: owner.email, name: null, orchestrator_id: owner.orgId, role: "admin", clearance: "ZZ", is_owner: true,
      memberships: [{ orchestrator_id: owner.orgId, role: "admin", clearance: "ZZ" }],
    });
    expect((await http("GET", "/billing/status", undefined, await as(owner.token))).json).toEqual({
      status: "active", plan: "growth", plan_type: "cloud",
      // Paying is optional (payments.test.ts): none here, and Stripe is not set up.
      payment: { state: "none", plan: null, renews_at: null, can_manage: false, configured: false },
      // Growth's limits (plan-limits.test.ts), and, for the owner, the workspace's use of them.
      limits: { people: 25, computers: 15, per_person: 3, servers: 1 }, usage: { people: 1, computers: 0, servers: 0 },
    });
    expect((await http("GET", "/relay/workspace-users", undefined, await as(owner.token))).json).toEqual([
      { email: owner.email, name: null, role: "admin", clearance: "ZZ", tag: null, status: "active", last_seen: null },
    ]);
  });

  it("confirms once, and refuses a second subscription and someone else's", async () => {
    const owner = await signUp();
    const again = await http("POST", "/billing/confirm", { subscription_id: owner.subscription }, await as(owner.token));
    expect(again).toEqual({ status: 409, json: { detail: "Subscription is already active." } });
    expect((await http("POST", "/billing/subscribe", { plan: "starter" }, await as(owner.token))).json)
      .toEqual({ detail: "An active subscription already exists for this account." });
    const other = await http("POST", "/billing/checkout", { email: fresh("other"), password: "correct horse", plan: "starter" });
    expect((await http("POST", "/billing/confirm", { subscription_id: owner.subscription }, await as(other.json["token"]))).status).toBe(403);
    expect((await http("POST", "/billing/confirm", { subscription_id: crypto.randomUUID() }, await as(other.json["token"]))).status).toBe(404);
    expect((await http("POST", "/billing/checkout", { email: owner.email, password: "wrong password", plan: "starter" })).status).toBe(401);
    expect((await http("POST", "/billing/checkout", { email: fresh("x"), password: "correct horse", plan: "platinum" })).status).toBe(422);
  });

  it("lets a confirm retried after its 503 wait on the same workspace", async () => {
    const email = fresh("owner");
    const checkout = await http("POST", "/billing/checkout", { email, password: "correct horse", plan: "starter" });
    // As the first confirm leaves it when Provision outlasts its wait: active, no workspace yet.
    await env.DIRECTORY.prepare("UPDATE subscriptions SET status = 'active' WHERE id = ?").bind(checkout.json["subscription_id"]).run();
    const retried = await http("POST", "/billing/confirm", { subscription_id: checkout.json["subscription_id"] }, await as(checkout.json["token"]));
    expect(retried.status).toBe(200);
    expect((await claimsOf(retried.json["token"])).org).toMatch(/^[0-9a-f-]{36}$/);
  });

  it("changes the plan, and lets a member inherit the owner's", async () => {
    const owner = await signUp();
    expect((await http("POST", "/billing/change-plan", { plan: "starter" }, await as(owner.token))).json).toMatchObject({ role: "admin", plan: "starter" });
    const m = await member(owner);
    expect((await http("GET", "/billing/status", undefined, await as(m.token))).json).toEqual({
      status: "active", plan: "starter", plan_type: "cloud", payment: { state: "none", plan: null }, limits: { people: 5, computers: 3, per_person: 1, servers: 0 },
    });
    expect((await http("POST", "/billing/subscribe", { plan: "starter" }, await as(m.token))).json)
      .toEqual({ detail: "This account already belongs to another workspace, so it cannot start its own." });
  });

  it("answers /auth/me for someone in no workspace", async () => {
    const reg = await http("POST", "/auth/register", { email: fresh("solo"), password: "correct horse" });
    expect((await http("GET", "/auth/me", undefined, await as(reg.json["token"]))).json)
      .toMatchObject({ orchestrator_id: null, role: "user", clearance: "A", is_owner: false, memberships: [] });
  });
});

describe("deleting one's own account", () => {
  it("refuses a member, who must ask an admin", async () => {
    const owner = await signUp();
    const m = await member(owner);
    expect(await http("DELETE", "/auth/account", undefined, await as(m.token)))
      .toEqual({ status: 403, json: { detail: "Members of a workspace cannot delete their own account. Ask a workspace admin." } });
  });

  it("deletes a solo account: its tokens die, signing in restores it, and the Workflow purges it otherwise", async () => {
    await using workflows = await introspectWorkflow(env.DELETE_ACCOUNT);
    const email = fresh("solo");
    const reg = await http("POST", "/auth/register", { email, password: "correct horse" });
    const headers = await as(reg.json["token"]);
    expect((await http("DELETE", "/auth/account", undefined, headers)).status).toBe(204);
    expect((await http("POST", "/auth/refresh", { refresh_token: reg.json["refresh_token"] })).status).toBe(401);
    expect((await http("GET", "/auth/me", undefined, headers)).status).toBe(401);
    expect(await workflows.get()).toHaveLength(1);

    const back = await http("POST", "/auth/login", { email, password: "correct horse" });
    expect(back.json["account_restored"]).toBe(true);

    // Deleted again, and this time nobody comes back: the purge.
    expect((await http("DELETE", "/auth/account", undefined, await as(back.json["token"]))).status).toBe(204);
    const row = await accountById(env.DIRECTORY, headers["X-Swarm-User"] ?? "");
    const at = (await env.ACCOUNT.getByName(`acct:${row?.user_id ?? ""}`).profile(row?.user_id ?? ""))?.deletion?.at ?? 0;
    const run = steps();
    expect(await deleteAccount(env, { userId: row?.user_id ?? "", deletedAt: at }, run)).toBe("purged");
    expect(run.names).toEqual(["until the warning", "warn", "until the purge", "purge"]);
    expect(mails.at(-1)).toEqual({ kind: "account_deletion_warning", to: email, purgeDate: purgeDate(at + 30 * 86_400_000), daysLeft: 29 });
    expect(await accountByIndex(env.DIRECTORY, await emailIndex(env, email))).toBeNull();
    expect((await http("POST", "/auth/register", { email, password: "correct horse" })).status).toBe(200);
  });

  it("finds a restore when it wakes, and stops", async () => {
    const email = fresh("solo");
    const reg = await http("POST", "/auth/register", { email, password: "correct horse" });
    const headers = await as(reg.json["token"]);
    await http("DELETE", "/auth/account", undefined, headers);
    const userId = headers["X-Swarm-User"] ?? "";
    const at = (await env.ACCOUNT.getByName(`acct:${userId}`).profile(userId))?.deletion?.at ?? 0;
    const run = steps({ "until the warning": async () => { await http("POST", "/auth/login", { email, password: "correct horse" }); } });
    expect(await deleteAccount(env, { userId, deletedAt: at }, run)).toBe("restored");
    expect(run.names).toEqual(["until the warning", "warn"]);
    expect(await accountById(env.DIRECTORY, userId)).toMatchObject({ status: "active" });
  });
});

describe("deleting a workspace", () => {
  it("suspends it, takes its members down and tells them, and its owner's sign-in brings everyone back", async () => {
    const owner = await signUp("Globex");
    const m = await member(owner);
    mails = [];
    expect((await http("DELETE", "/auth/account", undefined, await as(owner.token))).status).toBe(204);
    expect((await orgById(env.DIRECTORY, owner.orgId))?.status).toBe("suspended");
    const at = (await env.ACCOUNT.getByName(`acct:${owner.userId}`).profile(owner.userId))?.deletion?.at ?? 0;

    const run = steps({
      "until the warning": async () => {
        // Suspended: the member is out, and can't come back on their own.
        expect(await http("POST", "/auth/login", { email: m.email, password: "correct horse" }))
          .toEqual({ status: 403, json: { detail: "This workspace was deleted. Only its owner can restore it, by signing in." } });
        expect((await http("GET", "/auth/me", undefined, await as(m.token))).status).toBe(401);
        const back = await http("POST", "/auth/login", { email: owner.email, password: "correct horse" });
        expect(back.json["account_restored"]).toBe(true);
      },
    });
    expect(await deleteWorkspace(env, { orgId: owner.orgId, ownerUserId: owner.userId, deletedAt: at }, run)).toBe("restored");
    expect(mails).toEqual(expect.arrayContaining([
      { kind: "workspace_deleted", to: m.email, workspace: "Globex", by: owner.email, days: 30 },
      { kind: "workspace_restored", to: m.email, workspace: "Globex" },
    ]));
    expect((await orgById(env.DIRECTORY, owner.orgId))?.status).toBe("active");
    expect((await http("POST", "/auth/login", { email: m.email, password: "correct horse" })).status).toBe(200);
    const users = (await http("GET", "/relay/workspace-users", undefined, await as((await http("POST", "/auth/login", { email: owner.email, password: "correct horse" })).json["token"]))).json as unknown as Json[];
    expect(users.map((u) => u["email"]).sort()).toEqual([owner.email, m.email].sort());
  });

  it("purges everything at the end of the grace period, through the Workflow", async () => {
    await using workflows = await introspectWorkflow(env.DELETE_WORKSPACE);
    await workflows.modifyAll(async (m) => { await m.disableSleeps(); });
    const owner = await signUp("Hooli");
    const m = await member(owner);
    await env.QUERY_EVENTS_BUCKET.put(`${owner.orgId}/2026-10-26/x.parquet`, "events");
    expect((await http("DELETE", "/auth/account", undefined, await as(owner.token))).status).toBe(204);
    const [instance] = await workflows.get();
    if (instance === undefined) throw new Error("no workflow");
    await instance.waitForStatus("complete");
    expect(await instance.getOutput()).toBe("purged");
    expect(await orgById(env.DIRECTORY, owner.orgId)).toBeNull();
    expect(await accountById(env.DIRECTORY, owner.userId)).toBeNull();
    expect(await accountById(env.DIRECTORY, m.userId)).toBeNull();
    expect(await env.ACCOUNT.getByName(`acct:${m.userId}`).profile(m.userId)).toBeNull();
    await expect(Promise.resolve(env.ORG.getByName(`org:${owner.orgId}`).about(owner.orgId))).rejects.toThrow();
    expect((await env.QUERY_EVENTS_BUCKET.list({ prefix: `${owner.orgId}/` })).objects).toEqual([]);
    expect(mails.map((x) => x.kind)).toEqual(expect.arrayContaining(["workspace_deleted", "workspace_deletion_warning"]));
    // Both emails may be used again.
    expect((await http("POST", "/auth/register", { email: m.email, password: "correct horse" })).status).toBe(200);
  });
});

describe("an administrator's deletion", () => {
  it("warns whoever deleted them, then purges them from the workspace", async () => {
    const owner = await signUp("Umbrella");
    const m = await member(owner);
    await http("POST", "/relay/workspace-users/remove", { email: m.email }, await as(owner.token));
    const at = (await env.ACCOUNT.getByName(`acct:${m.userId}`).profile(m.userId))?.deletion?.at ?? 0;
    const run = steps();
    expect(await deleteAccount(env, { userId: m.userId, deletedAt: at }, run)).toBe("purged");
    expect(mails.at(-1)).toMatchObject({ kind: "member_deletion_warning", to: owner.email, member: m.email, workspace: "Umbrella" });
    expect((await env.ORG.getByName(`org:${owner.orgId}`).roster(owner.orgId)).members).toEqual([owner.userId]);
    expect(await accountById(env.DIRECTORY, m.userId)).toBeNull();
  });
});

describe("the reconciler", () => {
  it("finds no drift, until the directory says someone is in an org that doesn't have them", async () => {
    const owner = await signUp();
    await member(owner);
    const clean = await reconcile(env, steps());
    expect(clean.drifted).toBe(0);
    expect(clean.orgs).toBeGreaterThan(0);
    const stray = await http("POST", "/auth/register", { email: fresh("stray"), password: "correct horse" });
    await env.DIRECTORY.prepare("UPDATE account_index SET org_id = ? WHERE user_id = ?").bind(owner.orgId, (await claimsOf(stray.json["token"])).sub).run();
    expect((await reconcile(env, steps())).drifted).toBe(1);
    await env.DIRECTORY.prepare("UPDATE account_index SET org_id = NULL WHERE user_id = ?").bind((await claimsOf(stray.json["token"])).sub).run();
  });
});
