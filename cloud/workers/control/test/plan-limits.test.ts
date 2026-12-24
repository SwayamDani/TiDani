// What each plan allows (src/accounts/plan-limits.ts): people and computers, refused at the
// limit with 409 plan_limit when added, invited, restored or registered, and when a plan is
// changed to one the workspace is already over; Enterprise unlimited and never self-serve;
// GET /billing/status's limits and usage.

import { encodePublicKey, keysFromJwks, verifyAccessToken } from "@swarm/crypto";
import { runInDurableObject } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { accountById, accountByIndex, emailIndex } from "../src/directory.ts";
import { limitsOf, overLimits, PLAN_LIMITS } from "../src/accounts/plan-limits.ts";
import type { Mail } from "../src/mail.ts";
import type { OrgDO } from "../src/org.ts";
import { PLATFORM_NAME } from "../src/platform.ts";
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
type Headers = Record<string, string>;

async function http(method: string, path: string, body?: unknown, headers: Headers = {}): Promise<{ status: number; json: Json }> {
  const init: RequestInit = { method, headers: { "Content-Type": "application/json", ...headers } };
  if (body !== undefined) init.body = JSON.stringify(body);
  const r = await exports.default.fetch(`https://control.internal${path}`, init);
  const text = await r.text();
  return { status: r.status, json: text === "" ? {} : JSON.parse(text) as Json };
}

const fresh = (tag: string) => `${tag}-${crypto.randomUUID().slice(0, 8)}@example.com`;
const PEOPLE = (n: number) => ({ detail: `Your plan allows up to ${String(n)} people. Remove someone or change your plan.`, code: "plan_limit" });
const COMPUTERS = (n: number) => ({ detail: `Your plan allows up to ${String(n)} computers. Remove one or change your plan.`, code: "plan_limit" });

async function claimsOf(token: unknown) {
  const jwks = await env.PLATFORM.getByName(PLATFORM_NAME).jwks();
  return verifyAccessToken(String(token), { keys: await keysFromJwks(jwks), issuer: env.AUTH_ISSUER });
}

/** An owner with a workspace on `plan`, made by checkout and confirm; `as` names anyone in it as the gateway would. */
async function workspace(plan: "starter" | "growth" | "enterprise" = "starter") {
  const email = fresh("owner");
  const checkout = await http("POST", "/billing/checkout", { email, password: "correct horse", plan: plan === "enterprise" ? "growth" : plan });
  expect(checkout.status).toBe(201);
  const claims = await claimsOf(checkout.json["token"]);
  const confirm = await http("POST", "/billing/confirm", { subscription_id: checkout.json["subscription_id"] }, {
    "X-Swarm-User": claims.sub, "X-Swarm-Email": email, "X-Swarm-Epoch": String(claims.epoch),
  });
  expect(confirm.status).toBe(200);
  const orgId = (await claimsOf(confirm.json["token"])).org ?? "";
  if (plan === "enterprise") await setPlan(orgId, "enterprise");
  const as = (who: { userId: string; email: string }): Headers => ({ "X-Swarm-User": who.userId, "X-Swarm-Org": orgId, "X-Swarm-Email": who.email, "X-Swarm-Epoch": "0" });
  const owner = { userId: claims.sub, email };
  const ownerEpoch = (await claimsOf(confirm.json["token"])).epoch;
  return { orgId, owner, as, ownerHeaders: { ...as(owner), "X-Swarm-Epoch": String(ownerEpoch) } };
}

type Space = Awaited<ReturnType<typeof workspace>>;

/** As we set Enterprise by hand (infra/README.md). */
async function setPlan(orgId: string, plan: string) {
  await env.DIRECTORY.prepare("UPDATE org_index SET plan = ? WHERE org_id = ?").bind(plan, orgId).run();
  await env.DIRECTORY.prepare("UPDATE subscriptions SET plan = ? WHERE user_id = (SELECT owner_user_id FROM org_index WHERE org_id = ?)").bind(plan, orgId).run();
}

/** Invite someone (they stay pending): who they are. */
async function invite(s: Space, role = "user"): Promise<{ userId: string; email: string }> {
  const email = fresh("p");
  const r = await http("POST", "/relay/workspace-users/add", { email, role }, s.ownerHeaders);
  expect(r.status).toBe(200);
  const row = await accountByIndex(env.DIRECTORY, await emailIndex(env, email));
  return { userId: row?.user_id ?? "", email };
}

const register = (s: Space, who: { userId: string; email: string }, name: string) =>
  http("POST", "/aligner/register", { node_name: name }, s.as(who));

describe("the limits", () => {
  it("are one table: Starter 5 people and 3 computers, Growth 25 and 15, Enterprise none; no plan, none", () => {
    expect(PLAN_LIMITS).toEqual({
      starter: { people: 5, computers: 3, perPerson: 1, servers: 0 },
      growth: { people: 25, computers: 15, perPerson: 3, servers: 1 },
      enterprise: { people: null, computers: null, perPerson: null, servers: null },
    });
    const none = { people: null, computers: null, perPerson: null, servers: null };
    expect(limitsOf(null)).toEqual(none);
    expect(limitsOf("platinum")).toEqual(none);
    expect(overLimits({ people: 5, computers: 3, servers: 0 }, PLAN_LIMITS.starter)).toBeNull();
    expect(overLimits({ people: 6, computers: 4, servers: 0 }, PLAN_LIMITS.starter)).toEqual({ kind: "people", n: 5 });
    expect(overLimits({ people: 5, computers: 4, servers: 0 }, PLAN_LIMITS.starter)).toEqual({ kind: "computers", n: 3 });
    expect(overLimits({ people: 5, computers: 3, servers: 1 }, PLAN_LIMITS.starter)).toEqual({ kind: "servers", n: 0 });
    expect(overLimits({ people: 5, computers: 3, servers: 0, maxPerPerson: 2 }, PLAN_LIMITS.starter)).toEqual({ kind: "per_person", n: 1 });
    expect(overLimits({ people: 999, computers: 999, servers: 99, maxPerPerson: 99 }, PLAN_LIMITS.enterprise)).toBeNull();
  });
});

describe("people", () => {
  it("lets in exactly the plan's number, pending invites and the owner counted, and refuses one more", async () => {
    const s = await workspace("starter");
    const invited = [];
    for (let i = 0; i < 4; i++) invited.push(await invite(s));
    const refused = await http("POST", "/relay/workspace-users/add", { email: fresh("sixth") }, s.ownerHeaders);
    expect(refused).toEqual({ status: 409, json: PEOPLE(5) });
    // The other spelling too, and nobody was made, joined or mailed.
    const other = fresh("seventh");
    expect(await http("POST", "/relay/users/add", { email: other }, s.ownerHeaders)).toEqual({ status: 409, json: PEOPLE(5) });
    expect(await accountByIndex(env.DIRECTORY, await emailIndex(env, other))).toBeNull();
    expect(mails.filter((m) => m.kind === "invite")).toHaveLength(4);

    // Someone already in: a role change takes no more room; a pending person's link is no new count.
    const first = invited[0];
    if (first === undefined) throw new Error("none invited");
    expect((await http("POST", "/relay/workspace-users/add", { email: first.email, role: "admin" }, s.ownerHeaders)).status).toBe(200);
    expect((await http("POST", "/relay/workspace-users/invite-link", { email: first.email }, s.ownerHeaders)).status).toBe(200);
    expect((await http("POST", "/relay/workspace-users/resend-invite", { email: first.email }, s.ownerHeaders)).status).toBe(200);

    const status = await http("GET", "/billing/status", undefined, s.ownerHeaders);
    expect(status.json).toMatchObject({ limits: { people: 5, computers: 3, per_person: 1, servers: 0 }, usage: { people: 5, computers: 0, servers: 0 } });
  });

  it("frees a place when someone is removed, and refuses restoring them once it is taken", async () => {
    const s = await workspace("starter");
    const people = [];
    for (let i = 0; i < 4; i++) people.push(await invite(s));
    const [gone, alsoGone] = people;
    if (gone === undefined || alsoGone === undefined) throw new Error("none invited");
    expect((await http("POST", "/relay/workspace-users/remove", { email: gone.email }, s.ownerHeaders)).status).toBe(200);
    await invite(s);
    expect(await http("POST", "/relay/workspace-users/restore", { email: gone.email }, s.ownerHeaders)).toEqual({ status: 409, json: PEOPLE(5) });
    // Refused before their account was touched: still deleted.
    expect((await accountById(env.DIRECTORY, gone.userId))?.status).toBe("deleted_grace");
    // Room again: the restore goes through.
    expect((await http("POST", "/relay/workspace-users/remove", { email: alsoGone.email }, s.ownerHeaders)).status).toBe(200);
    expect((await http("POST", "/relay/workspace-users/restore", { email: gone.email }, s.ownerHeaders)).status).toBe(200);
    expect((await http("GET", "/billing/status", undefined, s.ownerHeaders)).json["usage"]).toEqual({ people: 5, computers: 0, servers: 0 });
  });

  it("keeps the closed beta's 403 first", async () => {
    const s = await workspace("starter");
    for (let i = 0; i < 4; i++) await invite(s);
    const mutable = env as { ALLOWED_EMAILS?: string };
    mutable.ALLOWED_EMAILS = "@allowed.example";
    try {
      const r = await http("POST", "/relay/workspace-users/add", { email: fresh("outsider") }, s.ownerHeaders);
      expect(r.status).toBe(403);
      expect(r.json["code"]).toBe("beta_closed");
    } finally {
      delete mutable.ALLOWED_EMAILS;
    }
  });

  it("has no limit on Enterprise", async () => {
    const s = await workspace("enterprise");
    for (let i = 0; i < 26; i++) await invite(s);
    const status = await http("GET", "/billing/status", undefined, s.ownerHeaders);
    expect(status.json).toMatchObject({ plan: "enterprise", limits: { people: null, computers: null, per_person: null, servers: null }, usage: { people: 27, computers: 0, servers: 0 } });
  });
});

describe("computers", () => {
  it("registers exactly the plan's number, never counts a computer registering again, and refuses one more", async () => {
    const s = await workspace("starter");
    const a = await invite(s);
    const b = await invite(s);
    const c = await invite(s);
    expect((await register(s, s.owner, "owner-pc")).status).toBe(200);
    expect((await register(s, a, "a-pc")).status).toBe(200);
    expect((await register(s, b, "b-pc")).status).toBe(200);
    // At the limit: the same person's computer again, renamed, is the same computer.
    expect((await register(s, a, "a-pc")).status).toBe(200);
    expect((await register(s, a, "a-laptop")).status).toBe(200);
    // A fourth is refused, with words the desktop app shows as they are.
    expect(await register(s, c, "c-pc")).toEqual({ status: 409, json: COMPUTERS(3) });
    expect((await http("GET", "/billing/status", undefined, s.ownerHeaders)).json["usage"]).toEqual({ people: 4, computers: 3, servers: 0 });

    // A removed computer is not counted; coming back, it is a new one again.
    expect((await http("POST", "/relay/nodes/a-laptop/remove", undefined, s.ownerHeaders)).status).toBe(200);
    expect((await register(s, c, "c-pc")).status).toBe(200);
    expect(await register(s, a, "a-laptop")).toEqual({ status: 409, json: COMPUTERS(3) });
  });

  it("has no limit on Enterprise", async () => {
    const s = await workspace("enterprise");
    for (let i = 0; i < 4; i++) expect((await register(s, await invite(s), `pc-${String(i)}`)).status).toBe(200);
  });
});

describe("POST /billing/change-plan", () => {
  it("refuses a plan the workspace is already over, naming what to remove, and allows it once within", async () => {
    const s = await workspace("growth");
    const people = [];
    for (let i = 0; i < 5; i++) people.push(await invite(s));
    expect(await http("POST", "/billing/change-plan", { plan: "starter" }, s.ownerHeaders)).toEqual({ status: 409, json: PEOPLE(5) });
    const [one, ...rest] = people;
    if (one === undefined) throw new Error("none invited");
    expect((await http("POST", "/relay/workspace-users/remove", { email: one.email }, s.ownerHeaders)).status).toBe(200);
    // People fit now (5); computers are over (4 of 3).
    for (const [i, p] of rest.entries()) expect((await register(s, p, `pc-${String(i)}`)).status).toBe(200);
    expect(await http("POST", "/billing/change-plan", { plan: "starter" }, s.ownerHeaders)).toEqual({ status: 409, json: COMPUTERS(3) });
    expect((await http("POST", "/relay/nodes/pc-0/remove", undefined, s.ownerHeaders)).status).toBe(200);
    const moved = await http("POST", "/billing/change-plan", { plan: "starter" }, s.ownerHeaders);
    expect(moved.status).toBe(200);
    expect(moved.json["plan"]).toBe("starter");
    // An upgrade is never refused.
    expect((await http("POST", "/billing/change-plan", { plan: "growth" }, s.ownerHeaders)).status).toBe(200);
  });

  it("never signs up to Enterprise self-serve (checkout or subscribe)", async () => {
    const sales = { detail: "Enterprise is arranged with us: contact us.", code: "contact_sales" };
    const checkout = await http("POST", "/billing/checkout", { email: fresh("ent"), password: "correct horse", plan: "enterprise" });
    expect({ status: checkout.status, ...checkout.json }).toEqual({ status: 409, ...sales });
    const o = await workspace("starter");
    const subscribe = await http("POST", "/billing/subscribe", { plan: "enterprise" }, o.as(o.owner));
    expect({ status: subscribe.status, detail: subscribe.json["detail"], code: subscribe.json["code"] }).toEqual({ status: 409, ...sales });
  });

  it("never moves to Enterprise self-serve", async () => {
    const s = await workspace("starter");
    expect(await http("POST", "/billing/change-plan", { plan: "enterprise" }, s.ownerHeaders))
      .toEqual({ status: 409, json: { detail: "Enterprise is arranged with us: contact us.", code: "contact_sales" } });
    expect((await http("GET", "/billing/status", undefined, s.ownerHeaders)).json["plan"]).toBe("starter");
  });

  it("keeps a workspace over its limits working: nothing is removed, only adding is refused", async () => {
    const s = await workspace("growth");
    for (let i = 0; i < 6; i++) await invite(s);
    // Set by hand (as Enterprise is), below what it holds.
    await setPlan(s.orgId, "starter");
    const status = await http("GET", "/billing/status", undefined, s.ownerHeaders);
    expect(status.json).toMatchObject({ plan: "starter", limits: { people: 5, computers: 3, per_person: 1, servers: 0 }, usage: { people: 7, computers: 0, servers: 0 } });
    expect((await http("GET", "/relay/workspace-users", undefined, s.ownerHeaders)).json).toHaveLength(7);
    expect(await http("POST", "/relay/workspace-users/add", { email: fresh("more") }, s.ownerHeaders)).toEqual({ status: 409, json: PEOPLE(5) });
  });
});

describe("GET /billing/status", () => {
  it("shows the limits to everyone, and the usage to the owner and admins only", async () => {
    const s = await workspace("starter");
    const admin = await invite(s, "admin");
    const member = await invite(s);
    const owner = await http("GET", "/billing/status", undefined, s.ownerHeaders);
    expect(owner.json).toMatchObject({ limits: { people: 5, computers: 3, per_person: 1, servers: 0 }, usage: { people: 3, computers: 0, servers: 0 } });
    const asAdmin = await http("GET", "/billing/status", undefined, s.as(admin));
    expect(asAdmin.json).toMatchObject({ limits: { people: 5, computers: 3, per_person: 1, servers: 0 }, usage: { people: 3, computers: 0, servers: 0 } });
    const asMember = await http("GET", "/billing/status", undefined, s.as(member));
    expect(asMember.json["limits"]).toEqual({ people: 5, computers: 3, per_person: 1, servers: 0 });
    expect(asMember.json).not.toHaveProperty("usage");
  });

  it("has no limits and no usage without a plan or a workspace", async () => {
    const reg = await http("POST", "/auth/register", { email: fresh("solo"), password: "correct horse" });
    const c = await claimsOf(reg.json["token"]);
    const r = await http("GET", "/billing/status", undefined, { "X-Swarm-User": c.sub, "X-Swarm-Epoch": String(c.epoch) });
    expect(r.json).toEqual({
      status: "none", plan: null, plan_type: "cloud", limits: { people: null, computers: null, per_person: null, servers: null },
      payment: { state: "none", plan: null, renews_at: null, can_manage: false, configured: false },
    });
  });
});

// --- Several computers per person, and servers ------------------------------------------

const PER_PERSON = (n: number) => ({
  detail: n === 1
    ? "Your plan allows 1 computer per person. Remove your other computer or change your plan."
    : `Your plan allows ${String(n)} computers per person. Remove one of your computers or change your plan.`,
  code: "plan_limit",
});
const SERVERS = (n: number) => ({ detail: `Your plan allows up to ${String(n)} ${n === 1 ? "server" : "servers"}. Remove one or change your plan.`, code: "plan_limit" });
const NO_SERVERS = { detail: "Your plan does not include servers: servers need the Growth plan. Change your plan to add one.", code: "plan_limit" };
const BAD_KEY = { detail: "This enrollment key is not valid. Ask an admin for a new one.", code: undefined };

async function newKey(): Promise<string> {
  const pair = (await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"])) as CryptoKeyPair;
  return encodePublicKey(new Uint8Array((await crypto.subtle.exportKey("raw", pair.publicKey)) as ArrayBuffer));
}

const registerKeyed = (s: Space, who: { userId: string; email: string }, name: string, key: string) =>
  http("POST", "/aligner/register", { node_name: name, device_public_key: key }, s.as(who));

const nodesOf = async (s: Space, who: { userId: string; email: string }) =>
  (await http("GET", "/relay/nodes", undefined, s.as(who))).json as unknown as { name: string; node_id: string; kind: string; owner: string | null; owned_by_caller: boolean }[];

const sqlOf = <T>(s: Space, fn: (sql: SqlStorage) => T): Promise<T> =>
  runInDurableObject(env.ORG.getByName(`org:${s.orgId}`), (_i: OrgDO, state) => fn(state.storage.sql));

describe("computers per person", () => {
  it("lets a person on Growth have three, refuses a fourth, and counts each person apart", async () => {
    const s = await workspace("growth");
    const ids: unknown[] = [];
    for (let i = 0; i < 3; i++) {
      const r = await registerKeyed(s, s.owner, `pc-${String(i)}`, await newKey());
      expect(r.status).toBe(200);
      ids.push(r.json["node_id"]);
    }
    expect(new Set(ids).size).toBe(3);
    expect(await registerKeyed(s, s.owner, "pc-3", await newKey())).toEqual({ status: 409, json: PER_PERSON(3) });
    const other = await invite(s);
    expect((await registerKeyed(s, other, "other-pc", await newKey())).status).toBe(200);
    expect((await http("GET", "/billing/status", undefined, s.ownerHeaders)).json["usage"]).toEqual({ people: 2, computers: 4, servers: 0 });
    // The list says whose each is, and which are the caller's.
    const list = await nodesOf(s, s.owner);
    expect(list.map((n) => [n.name, n.kind, n.owner, n.owned_by_caller])).toEqual([
      ["other-pc", "computer", other.email, false],
      ["pc-0", "computer", s.owner.email, true], ["pc-1", "computer", s.owner.email, true], ["pc-2", "computer", s.owner.email, true],
    ]);
    expect(list.map((n) => n.node_id).sort()).toEqual([...ids, list.find((n) => n.name === "other-pc")?.node_id].sort());
  });

  it("allows one on Starter and refuses a second, whose words say to remove the other", async () => {
    const s = await workspace("starter");
    expect((await registerKeyed(s, s.owner, "first", await newKey())).status).toBe(200);
    expect(await registerKeyed(s, s.owner, "second", await newKey())).toEqual({ status: 409, json: PER_PERSON(1) });
  });

  it("is the same computer for the same key, whatever its name, even at the limit", async () => {
    const s = await workspace("starter");
    const key = await newKey();
    const first = await registerKeyed(s, s.owner, "desk", key);
    const renamed = await registerKeyed(s, s.owner, "desk-renamed", key);
    expect(renamed.status).toBe(200);
    expect(renamed.json["node_id"]).toBe(first.json["node_id"]);
    expect((await nodesOf(s, s.owner)).map((n) => n.name)).toEqual(["desk-renamed"]);
    expect((await http("GET", "/billing/status", undefined, s.ownerHeaders)).json["usage"]).toMatchObject({ computers: 1 });
  });

  it("reuses a computer from before device keys as the person's, and gives it the key", async () => {
    const s = await workspace("starter");
    const legacy = crypto.randomUUID();
    await sqlOf(s, (sql) => {
      sql.exec("INSERT INTO nodes (id, name, owner_user_id, status, created_at) VALUES (?, 'old', ?, 'active', 1)", legacy, s.owner.userId);
    });
    const key = await newKey();
    const r = await registerKeyed(s, s.owner, "old", key);
    expect(r.status).toBe(200);
    expect(r.json["node_id"]).toBe(legacy);
    expect(await sqlOf(s, (sql) => sql.exec<{ k: string }>("SELECT device_public_key AS k FROM nodes WHERE id = ?", legacy).one().k)).toBe(key);
    // Without a key it is still that computer, never another.
    expect((await http("POST", "/aligner/register", { node_name: "old" }, s.as(s.owner))).json["node_id"]).toBe(legacy);
    // Now keyed, a different key is a different computer: Starter refuses it.
    expect(await registerKeyed(s, s.owner, "new", await newKey())).toEqual({ status: 409, json: PER_PERSON(1) });
  });

  it("counts a removed computer coming back as a new one, and frees its name", async () => {
    const s = await workspace("starter");
    const key = await newKey();
    const first = await registerKeyed(s, s.owner, "desk", key);
    expect((await http("POST", "/relay/nodes/desk/remove", undefined, s.ownerHeaders)).status).toBe(200);
    const again = await registerKeyed(s, s.owner, "desk", key);
    expect(again.status).toBe(200);
    expect(again.json["node_id"]).not.toBe(first.json["node_id"]);
    expect((await http("GET", "/billing/status", undefined, s.ownerHeaders)).json["usage"]).toMatchObject({ computers: 1 });
  });

  it("lets a person remove their own computer and an admin anyone's, but not a member someone else's", async () => {
    const s = await workspace("growth");
    const member = await invite(s);
    const other = await invite(s);
    expect((await registerKeyed(s, member, "m-1", await newKey())).status).toBe(200);
    expect((await registerKeyed(s, member, "m-2", await newKey())).status).toBe(200);
    expect((await registerKeyed(s, other, "o-1", await newKey())).status).toBe(200);
    expect((await http("POST", "/relay/nodes/o-1/remove", undefined, s.as(member))).status).toBe(403);
    expect((await http("POST", "/relay/nodes/m-1/remove", undefined, s.as(member))).status).toBe(200);
    expect((await nodesOf(s, s.owner)).map((n) => n.name)).toEqual(["m-2", "o-1"]);
    expect((await http("POST", "/relay/nodes/o-1/remove", undefined, s.ownerHeaders)).status).toBe(200);
    // The room is theirs again.
    expect((await registerKeyed(s, member, "m-3", await newKey())).status).toBe(200);
  });

  it("refuses a computer past the workspace total even under the per-person limit", async () => {
    const s = await workspace("starter");
    for (let i = 0; i < 3; i++) expect((await registerKeyed(s, await invite(s), `pc-${String(i)}`, await newKey())).status).toBe(200);
    expect(await registerKeyed(s, s.owner, "owner-pc", await newKey())).toEqual({ status: 409, json: COMPUTERS(3) });
  });

  it("has no limit on Enterprise", async () => {
    const s = await workspace("enterprise");
    for (let i = 0; i < 5; i++) expect((await registerKeyed(s, s.owner, `pc-${String(i)}`, await newKey())).status).toBe(200);
  });

  it("refuses a plan change that leaves a person over their per-person limit", async () => {
    const s = await workspace("growth");
    for (let i = 0; i < 2; i++) await registerKeyed(s, s.owner, `pc-${String(i)}`, await newKey());
    expect(await http("POST", "/billing/change-plan", { plan: "starter" }, s.ownerHeaders)).toEqual({ status: 409, json: PER_PERSON(1) });
    expect((await http("POST", "/relay/nodes/pc-1/remove", undefined, s.ownerHeaders)).status).toBe(200);
    expect((await http("POST", "/billing/change-plan", { plan: "starter" }, s.ownerHeaders)).status).toBe(200);
  });
});

const enrollKey = (s: Space, who: Headers = s.ownerHeaders) => http("POST", "/relay/server-nodes/enroll-key", {}, who);
const enroll = (key: unknown, name: string, deviceKey: unknown) => http("POST", "/aligner/enroll", { key, node_name: name, device_public_key: deviceKey });

describe("servers", () => {
  it("are not in Starter", async () => {
    const s = await workspace("starter");
    expect(await enrollKey(s)).toEqual({ status: 409, json: NO_SERVERS });
  });

  it("are enrolled with a single-use key an admin makes, and belong to the workspace", async () => {
    const s = await workspace("growth");
    const made = await enrollKey(s);
    expect(made.status).toBe(200);
    expect(Object.keys(made.json).sort()).toEqual(["expires_at", "key"]);
    const key = String(made.json["key"]);
    const secret = key.slice(key.indexOf(".") + 1);
    expect(key.startsWith(`${s.orgId}.`)).toBe(true);
    expect(secret).toMatch(/^[A-Za-z0-9_-]{43}$/);
    const expires = Date.parse(String(made.json["expires_at"]));
    expect(Math.abs(expires - (Date.now() + 24 * 3600 * 1000))).toBeLessThan(60_000);
    // Only a hash is stored.
    const stored = await sqlOf(s, (sql) => sql.exec<{ token_hash: string }>("SELECT token_hash FROM server_enroll_keys").toArray());
    expect(stored).toHaveLength(1);
    expect(JSON.stringify(stored)).not.toContain(secret);
    // The plan's one server is held by the key already: no second key.
    expect(await enrollKey(s)).toEqual({ status: 409, json: SERVERS(1) });

    const deviceKey = await newKey();
    const joined = await enroll(key, "rack-1", deviceKey);
    expect(joined.status).toBe(200);
    expect(joined.json).toEqual({
      orchestrator_id: s.orgId, grant_issuer: "swarm-server", grant_keys_path: `/.well-known/swarm-grant-keys/${s.orgId}`,
      node_id: joined.json["node_id"], node_name: "rack-1", role: "node", clearance: "A", min_clearance: "A", scope: "company", device_key: true,
    });
    // Spent.
    expect(await enroll(key, "rack-2", await newKey())).toMatchObject({ status: 403, json: { detail: BAD_KEY.detail } });
    // It is listed as the workspace's, and is nobody's computer.
    const mine = (await nodesOf(s, s.owner)).find((n) => n.name === "rack-1");
    expect(mine).toMatchObject({ kind: "server", owner: null, owned_by_caller: false, node_id: joined.json["node_id"] });
    expect((await http("GET", "/billing/status", undefined, s.ownerHeaders)).json["usage"]).toEqual({ people: 1, computers: 1, servers: 1 });
    // It may connect (no member runs it), and it takes nothing from the owner's three.
    expect(await env.ORG.getByName(`org:${s.orgId}`).nodeKey(s.orgId, String(joined.json["node_id"]))).toMatchObject({ ok: true, nodeName: "rack-1", devicePublicKey: deviceKey });
    for (let i = 0; i < 3; i++) expect((await registerKeyed(s, s.owner, `pc-${String(i)}`, await newKey())).status).toBe(200);
    // Both servers and computers have their limit; with the server gone, a new key is possible.
    expect(await enrollKey(s)).toEqual({ status: 409, json: SERVERS(1) });
    expect((await http("POST", "/relay/nodes/rack-1/remove", undefined, s.ownerHeaders)).status).toBe(200);
    expect((await enrollKey(s)).status).toBe(200);
  });

  it("are managed by admins only", async () => {
    const s = await workspace("growth");
    const member = await invite(s);
    const admin = await invite(s, "admin");
    expect(await enrollKey(s, s.as(member))).toMatchObject({ status: 403 });
    const made = await enrollKey(s, s.as(admin));
    expect(made.status).toBe(200);
    expect((await enroll(String(made.json["key"]), "rack", await newKey())).status).toBe(200);
    expect((await http("POST", "/relay/nodes/rack/remove", undefined, s.as(member))).status).toBe(403);
    expect((await http("POST", "/relay/nodes/rack/remove", undefined, s.as(admin))).status).toBe(200);
  });

  it("refuse every key that is not good the same way", async () => {
    const s = await workspace("growth");
    const key = String((await enrollKey(s)).json["key"]);
    const secret = key.slice(key.indexOf(".") + 1);
    const answers = [
      await enroll("garbage", "x", await newKey()),
      await enroll(`${s.orgId}.${secret.slice(0, 42)}${secret.endsWith("A") ? "B" : "A"}`, "x", await newKey()),
      await enroll(`${crypto.randomUUID()}.${secret}`, "x", await newKey()),
      await enroll(`${s.orgId}.`, "x", await newKey()),
    ];
    for (const a of answers) expect(a).toEqual({ status: 403, json: { detail: BAD_KEY.detail } });
    // Expired.
    await sqlOf(s, (sql) => { sql.exec("UPDATE server_enroll_keys SET expires_at = ?", Date.now() - 1); });
    expect(await enroll(key, "x", await newKey())).toEqual({ status: 403, json: { detail: BAD_KEY.detail } });
    // An expired key holds no place: another can be made.
    expect((await enrollKey(s)).status).toBe(200);
  });

  it("check the body, keep the key when the name is taken, and ask no one to sign in", async () => {
    const s = await workspace("growth");
    const key = String((await enrollKey(s)).json["key"]);
    expect((await enroll(key, "x", "not-a-key")).status).toBe(422);
    expect((await enroll(key, "x", undefined)).status).toBe(422);
    expect((await enroll(undefined, "x", await newKey())).status).toBe(422);
    expect((await registerKeyed(s, s.owner, "taken", await newKey())).status).toBe(200);
    expect(await enroll(key, "taken", await newKey())).toEqual({ status: 409, json: { detail: "Node name 'taken' is already taken in this workspace" } });
    // The refused tries spent nothing.
    expect((await enroll(key, "rack", await newKey())).status).toBe(200);
  });

  it("stay when a person's account is purged, which takes only their own computers", async () => {
    const s = await workspace("growth");
    const leaver = await invite(s);
    const key = String((await enrollKey(s)).json["key"]);
    expect((await enroll(key, "rack", await newKey())).status).toBe(200);
    expect((await registerKeyed(s, leaver, "l-1", await newKey())).status).toBe(200);
    expect((await registerKeyed(s, leaver, "l-2", await newKey())).status).toBe(200);
    expect((await registerKeyed(s, s.owner, "o-1", await newKey())).status).toBe(200);
    const gone = await env.ORG.getByName(`org:${s.orgId}`).forget(s.orgId, leaver.userId);
    expect(gone.nodes).toHaveLength(2);
    expect((await nodesOf(s, s.owner)).map((n) => n.name)).toEqual(["o-1", "rack"]);
  });
});
