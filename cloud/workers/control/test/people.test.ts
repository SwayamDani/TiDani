// P7: the admin endpoints that read or write someone's email, adding, deleting and restoring
// people across OrgDO, AccountDO and D1, and invite links.

import { keysFromJwks, verifyAccessToken } from "@swarm/crypto";
import { runInDurableObject } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { accountByIndex, emailIndex } from "../src/directory.ts";
import type { Mail } from "../src/mail.ts";
import { OrgKeys, rootFromEnv } from "../src/keys.ts";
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
type Who = { userId: string; email: string; epoch?: number };

const fresh = (tag: string) => `${tag}-${crypto.randomUUID().slice(0, 8)}@example.com`;

async function http(method: string, path: string, body?: unknown, headers: Record<string, string> = {}): Promise<{ status: number; json: unknown }> {
  const init: RequestInit = { method, headers: { "Content-Type": "application/json", ...headers } };
  if (body !== undefined) init.body = JSON.stringify(body);
  const r = await exports.default.fetch(`https://control.internal${path}`, init);
  const text = await r.text();
  return { status: r.status, json: text === "" ? null : JSON.parse(text) as unknown };
}

async function register(email: string, password = "correct horse"): Promise<Who> {
  const r = await http("POST", "/auth/register", { email, password });
  if (r.status !== 200) throw new Error(`register ${String(r.status)}`);
  const row = await accountByIndex(env.DIRECTORY, await emailIndex(env, email));
  return { userId: row?.user_id ?? "", email };
}

/** A workspace whose owner signed up: OrgDO, the directory, and the owner seated as Provision will seat them. */
async function workspace(name = "Acme") {
  const orgId = crypto.randomUUID();
  const owner = await register(fresh("owner"));
  const org = env.ORG.getByName(`org:${orgId}`);
  await org.create(orgId, { name, ownerUserId: owner.userId });
  await env.DIRECTORY.prepare("INSERT INTO org_index (org_id, flags, owner_user_id, plan) VALUES (?, '{\"org\":\"orgdo\"}', ?, 'starter')").bind(orgId, owner.userId).run();
  await env.DIRECTORY.prepare("UPDATE account_index SET org_id = ? WHERE user_id = ?").bind(orgId, owner.userId).run();
  const seated = await org.people(orgId, owner, { op: "add", person: { userId: owner.userId, email: owner.email, role: "admin", clearance: "ZZ", activated: true } });
  expect(seated.status).toBe(200);
  const as = (who: Who): Record<string, string> => ({ "X-Swarm-User": who.userId, "X-Swarm-Org": orgId, "X-Swarm-Email": who.email, "X-Swarm-Epoch": String(who.epoch ?? 0) });
  return { orgId, owner, org, as };
}

type Space = Awaited<ReturnType<typeof workspace>>;

/** Invite `email` as the owner, and accept the link they were mailed; returns them signed up. */
async function join(s: Space, email: string, role = "user", clearance = "C"): Promise<Who & { token: string }> {
  expect((await http("POST", "/relay/workspace-users/add", { email, role, clearance }, s.as(s.owner))).status).toBe(200);
  const invite = mails.filter((m) => m.kind === "invite" && m.to === email).at(-1);
  if (invite?.kind !== "invite") throw new Error("no invite mailed");
  const token = new URL(invite.joinUrl).searchParams.get("token") ?? "";
  const accepted = await http("POST", "/auth/accept-invite", { token, password: "correct horse" });
  expect(accepted.status).toBe(200);
  const row = await accountByIndex(env.DIRECTORY, await emailIndex(env, email));
  const access = String((accepted.json as Json)["token"]);
  // Setting the password moved their epoch: their token carries the new one.
  return { userId: row?.user_id ?? "", email, token: access, epoch: (await claimsOf(access)).epoch };
}

async function claimsOf(token: string) {
  const jwks = await env.PLATFORM.getByName(PLATFORM_NAME).jwks();
  return verifyAccessToken(token, { keys: await keysFromJwks(jwks), issuer: env.AUTH_ISSUER });
}

describe("inviting people", () => {
  it("makes the invitee's account, names the org in the directory, and lists them pending", async () => {
    const s = await workspace();
    const email = fresh("ada");
    const added = await http("POST", "/relay/workspace-users/add", { email: email.toUpperCase(), role: "user", clearance: "C" }, s.as(s.owner));
    expect(added.status).toBe(200);
    expect(added.json).toMatchObject({ success: true, email });
    expect(Object.keys(added.json as Json).sort()).toEqual(["email", "expires_at", "invite_url", "success"]);
    const row = await accountByIndex(env.DIRECTORY, await emailIndex(env, email));
    expect(row?.org_id).toBe(s.orgId);
    const invite = mails.find((m) => m.kind === "invite");
    if (invite?.kind !== "invite") throw new Error("no invite");
    expect(invite).toMatchObject({ to: email, workspace: "Acme" });
    expect(invite.joinUrl).toMatch(new RegExp(`/join/${s.orgId}\\?token=${s.orgId}\\.`));

    const list = await http("GET", "/relay/workspace-users", undefined, s.as(s.owner));
    expect(list.json).toEqual(expect.arrayContaining([
      { email, name: null, role: "user", clearance: "C", tag: null, status: "pending", last_seen: null },
      { email: s.owner.email, name: null, role: "admin", clearance: "ZZ", tag: null, status: "active", last_seen: null },
    ]));
    // The same through /relay/users, the web UI's name for it.
    expect((await http("GET", "/relay/users", undefined, s.as(s.owner))).json).toEqual(list.json);
  });

  it("answers the join page, takes the password once, and signs them into the org", async () => {
    const s = await workspace("Initech");
    const email = fresh("bob");
    await http("POST", "/relay/workspace-users/add", { email }, s.as(s.owner));
    const invite = mails.find((m) => m.kind === "invite");
    if (invite?.kind !== "invite") throw new Error("no invite");
    const token = new URL(invite.joinUrl).searchParams.get("token") ?? "";
    expect(await http("GET", `/auth/invite-info?token=${encodeURIComponent(token)}`)).toEqual({ status: 200, json: { email, orchestrator_name: "Initech" } });
    expect(await http("POST", "/auth/accept-invite", { token, password: "short" })).toEqual({ status: 422, json: { detail: "Password too short" } });
    const accepted = await http("POST", "/auth/accept-invite", { token, password: "correct horse" });
    expect(accepted.status).toBe(200);
    expect(await claimsOf(String((accepted.json as Json)["token"]))).toMatchObject({ email, org: s.orgId });
    expect(await http("POST", "/auth/accept-invite", { token, password: "correct horse" })).toEqual({ status: 404, json: { detail: "Invite not found or already used" } });
    expect((await http("GET", `/auth/invite-info?token=${encodeURIComponent(token)}`)).status).toBe(404);
    expect((await http("POST", "/auth/login", { email, password: "correct horse" })).status).toBe(200);
    const list = await http("GET", "/relay/workspace-users", undefined, s.as(s.owner));
    expect(list.json).toEqual(expect.arrayContaining([expect.objectContaining({ email, status: "active" })]));
  });

  it("refuses garbage tokens, and someone who belongs to another workspace", async () => {
    expect((await http("GET", "/auth/invite-info?token=nope")).status).toBe(404);
    expect((await http("GET", `/auth/invite-info?token=${crypto.randomUUID()}.abc`)).status).toBe(404);
    expect((await http("GET", "/auth/invite-info")).status).toBe(422);
    const a = await workspace();
    const b = await workspace();
    const email = fresh("both");
    await http("POST", "/relay/workspace-users/add", { email }, a.as(a.owner));
    expect(await http("POST", "/relay/workspace-users/add", { email }, b.as(b.owner)))
      .toEqual({ status: 409, json: { detail: "That person already belongs to another workspace." } });
    // Nor can anyone add another workspace's owner.
    expect((await http("POST", "/relay/workspace-users/add", { email: a.owner.email }, b.as(b.owner))).status).toBe(409);
    // Re-inviting into the same workspace updates them.
    expect((await http("POST", "/relay/workspace-users/add", { email, role: "admin", clearance: "F" }, a.as(a.owner))).status).toBe(200);
  });

  it("lets only an admin invite, and never above their own position", async () => {
    const s = await workspace();
    const user = await join(s, fresh("user"));
    const before = mails.length;
    const email = fresh("nope");
    expect(await http("POST", "/relay/workspace-users/add", { email }, s.as(user))).toEqual({ status: 403, json: { detail: "Admin role required" } });
    expect(await accountByIndex(env.DIRECTORY, await emailIndex(env, email))).toBeNull();
    expect(mails.length).toBe(before);
    const admin = await join(s, fresh("admin"), "admin", "C");
    expect((await http("POST", "/relay/workspace-users/add", { email, clearance: "F" }, s.as(admin))).status).toBe(403);
    expect((await http("POST", "/relay/workspace-users/add", {}, s.as(s.owner))).status).toBe(422);
    expect((await http("POST", "/relay/workspace-users/add", { email, role: "boss" }, s.as(s.owner))).status).toBe(400);
  });

  it("resends a pending invite, alike for anyone else", async () => {
    const s = await workspace();
    const email = fresh("late");
    await http("POST", "/relay/workspace-users/add", { email }, s.as(s.owner));
    mails = [];
    const generic = { status: 200, json: { success: true, detail: "If that email has a pending invite, a new activation link has been sent." } };
    expect(await http("POST", "/auth/resend-invite", { email })).toEqual(generic);
    expect(await http("POST", "/auth/resend-invite", { email: fresh("nobody") })).toEqual(generic);
    expect(await http("POST", "/auth/resend-invite", { email: s.owner.email })).toEqual(generic);
    expect(mails.map((m) => m.to)).toEqual([email]);
  });
});

describe("teams by email", () => {
  it("adds members by email, lists them, nests the tree, and removes them", async () => {
    const s = await workspace();
    const ada = await join(s, fresh("ada"));
    const created = await http("POST", "/relay/teams", { name: "Engineering" }, s.as(s.owner));
    const team = created.json as Json;
    const teamId = String(team["id"]);
    const sub = (await http("POST", "/relay/teams", { name: "Platform", parent_team_id: teamId }, s.as(s.owner))).json as Json;

    const added = await http("POST", `/relay/teams/${teamId}/members`, { email: ada.email, role: "manager" }, s.as(s.owner));
    expect(added.status).toBe(200);
    expect((added.json as Json)["members"]).toEqual([{ email: ada.email, name: null, role: "manager", clearance: team["level"] }]);
    expect(mails.at(-1)).toMatchObject({ kind: "team_invite", to: ada.email, team: "Engineering", workspace: "Acme", role: "manager" });

    expect((await http("GET", `/relay/teams/${teamId}`, undefined, s.as(ada))).json).toMatchObject({ name: "Engineering", members: [{ email: ada.email }] });
    expect((await http("GET", "/relay/teams", undefined, s.as(ada))).json).toEqual([
      expect.objectContaining({ name: "Engineering" }), expect.objectContaining({ name: "Platform" }),
    ]);
    // The owner sees the company tree; Ada sees the team she is in, with its child under it.
    const tree = (await http("GET", "/relay/teams/tree", undefined, s.as(s.owner))).json as Json[];
    expect(tree).toHaveLength(1);
    expect(tree[0]).toMatchObject({ id: teamId, members: [{ email: ada.email }], children: [expect.objectContaining({ id: sub["id"] })] });
    expect((await http("GET", "/relay/teams/tree", undefined, s.as(ada))).json).toEqual([expect.objectContaining({ id: teamId })]);
    expect((await http("GET", `/relay/users/${encodeURIComponent(ada.email)}/teams`, undefined, s.as(s.owner))).json)
      .toEqual([{ id: teamId, name: "Engineering", parent_team_id: null, role: "manager", clearance: team["level"] }]);

    // A manager sets clearance but can't promote; the owner can.
    expect((await http("PATCH", `/relay/teams/${teamId}/members/${encodeURIComponent(ada.email)}`, { clearance: "B" }, s.as(ada))).status).toBe(200);
    expect((await http("PATCH", `/relay/teams/${teamId}/members/${encodeURIComponent(ada.email)}`, { role: "admin", clearance: "B" }, s.as(ada))).status).toBe(403);
    expect((await http("PATCH", `/relay/teams/${teamId}/members/${encodeURIComponent(ada.email)}`, { role: "boss" }, s.as(s.owner))).json)
      .toEqual({ detail: "role must be one of ('member', 'lead', 'manager', 'admin')" });
    const renamed = await http("PATCH", `/relay/teams/${teamId}`, { name: "Eng", description: " builds " }, s.as(s.owner));
    expect(renamed.json).toMatchObject({ name: "Eng", description: "builds" });

    const removed = await http("DELETE", `/relay/teams/${teamId}/members/${encodeURIComponent(ada.email)}`, undefined, s.as(s.owner));
    expect((removed.json as Json)["members"]).toEqual([]);
    expect((await http("GET", `/relay/teams/${crypto.randomUUID()}`, undefined, s.as(s.owner))).status).toBe(404);
    expect((await http("GET", "/relay/teams/not-a-uuid", undefined, s.as(s.owner))).status).toBe(404);
  });

  it("refuses someone who is not in the workspace", async () => {
    const s = await workspace();
    const teamId = String(((await http("POST", "/relay/teams", { name: "Ops" }, s.as(s.owner))).json as Json)["id"]);
    expect(await http("POST", `/relay/teams/${teamId}/members`, { email: fresh("stranger") }, s.as(s.owner)))
      .toEqual({ status: 404, json: { detail: "That user is not in this workspace." } });
  });

  it("assigns and unassigns a node by name", async () => {
    const s = await workspace();
    const teamId = String(((await http("POST", "/relay/teams", { name: "Ops" }, s.as(s.owner))).json as Json)["id"]);
    await runInDurableObject(s.org, (_i: OrgDO, state) => {
      state.storage.sql.exec("INSERT INTO nodes (id, name, owner_user_id, scope, floor, status, created_at) VALUES (?, 'laptop', ?, 'team', 'A', 'active', 0)", crypto.randomUUID(), s.owner.userId);
    });
    expect((await http("POST", `/relay/teams/${teamId}/nodes`, { node_name: "laptop" }, s.as(s.owner))).json).toMatchObject({ nodes: ["laptop"] });
    expect((await http("DELETE", `/relay/teams/${teamId}/nodes/laptop`, undefined, s.as(s.owner))).json).toMatchObject({ nodes: [] });
  });

  it("sets tags and clearances by email", async () => {
    const s = await workspace("Hooli");
    const ada = await join(s, fresh("ada"));
    expect(await http("POST", `/relay/users/${encodeURIComponent(ada.email)}/tag`, { tag: " Staff " }, s.as(s.owner))).toEqual({ status: 200, json: { email: ada.email, tag: "Staff" } });
    expect((await http("POST", `/relay/users/${encodeURIComponent(s.owner.email)}/tag`, { tag: "x" }, s.as(ada))).status).toBe(403);
    expect(await http("POST", "/relay/workspace-users/clearance", { email: ada.email, role: "admin", clearance: "F" }, s.as(s.owner)))
      .toEqual({ status: 200, json: { success: true, email: ada.email } });
    expect((await http("GET", "/relay/workspace-users", undefined, s.as(s.owner))).json)
      .toEqual(expect.arrayContaining([expect.objectContaining({ email: ada.email, role: "admin", clearance: "F", tag: "Staff" })]));
    expect(await http("GET", "/relay/company", undefined, s.as(ada))).toEqual({ status: 200, json: { name: "Hooli" } });
  });
});

describe("deleting and restoring people", () => {
  it("deletes a member's account: their tokens die, they vanish, and the deletion can be cancelled", async () => {
    const s = await workspace("Globex");
    const ada = await join(s, fresh("ada"));
    const removed = await http("POST", "/relay/workspace-users/remove", { email: ada.email }, s.as(s.owner));
    expect(removed).toEqual({ status: 200, json: { success: true, email: ada.email } });
    expect(mails.at(-1)).toEqual({ kind: "member_removed", to: ada.email, workspace: "Globex" });
    expect((await accountByIndex(env.DIRECTORY, await emailIndex(env, ada.email)))?.status).toBe("deleted_grace");
    expect(await http("POST", "/auth/login", { email: ada.email, password: "correct horse" }))
      .toEqual({ status: 403, json: { detail: "This account was deleted by a workspace administrator." } });
    const list = (await http("GET", "/relay/workspace-users", undefined, s.as(s.owner))).json as Json[];
    expect(list.map((u) => u["email"])).not.toContain(ada.email);
    const pending = (await http("GET", "/relay/workspace-users/pending-deletions", undefined, s.as(s.owner))).json as Json[];
    expect(pending).toEqual([expect.objectContaining({ email: ada.email, deleted_by: s.owner.email })]);
    expect(Date.parse(String(pending[0]?.["purge_at"])) - Date.parse(String(pending[0]?.["deleted_at"]))).toBe(30 * 24 * 3600 * 1000);
    // Twice is a 404: there is no live member of that name any more.
    expect((await http("POST", "/relay/workspace-users/remove", { email: ada.email }, s.as(s.owner))).status).toBe(404);

    expect(await http("POST", "/relay/users/restore", { email: ada.email }, s.as(s.owner))).toEqual({ status: 200, json: { success: true, email: ada.email } });
    expect((await http("POST", "/auth/login", { email: ada.email, password: "correct horse" })).status).toBe(200);
    expect((await http("GET", "/relay/workspace-users/pending-deletions", undefined, s.as(s.owner))).json).toEqual([]);
    expect((await http("POST", "/relay/users/restore", { email: ada.email }, s.as(s.owner))).status).toBe(404);
  });

  it("follows the hierarchy: nobody deletes the owner, a user deletes nobody", async () => {
    const s = await workspace();
    const admin = await join(s, fresh("admin"), "admin");
    const user = await join(s, fresh("user"));
    expect(await http("POST", "/relay/workspace-users/remove", { email: s.owner.email }, s.as(admin)))
      .toEqual({ status: 403, json: { detail: "The workspace owner's account cannot be deleted this way." } });
    expect((await http("POST", "/relay/workspace-users/remove", { email: admin.email }, s.as(user))).status).toBe(403);
    expect((await http("POST", "/relay/workspace-users/remove", { email: fresh("ghost") }, s.as(s.owner))).status).toBe(404);
    expect((await http("POST", "/relay/workspace-users/remove", {}, s.as(s.owner))).json).toEqual({ detail: "email is required" });
    // An admin deletes a user; then only the owner, an admin or that admin may cancel it.
    expect((await http("POST", "/relay/workspace-users/remove", { email: user.email }, s.as(admin))).status).toBe(200);
    const other = await join(s, fresh("other"));
    expect((await http("GET", "/relay/workspace-users/pending-deletions", undefined, s.as(other))).json).toEqual([]);
    expect((await http("POST", "/relay/workspace-users/restore", { email: user.email }, s.as(other))).status).toBe(403);
    expect((await http("POST", "/relay/workspace-users/restore", { email: user.email }, s.as(admin))).status).toBe(200);
  });
});

describe("the audit trail", () => {
  it("holds ids, never an address, and shows the address to an admin reading it", async () => {
    const s = await workspace();
    const ada = await join(s, fresh("ada"));
    const created = await http("POST", "/relay/teams", { name: "Sales" }, s.as(s.owner));
    const teamId = String((created.json as Json)["id"]);
    await http("POST", `/relay/teams/${teamId}/members`, { email: ada.email, role: "member" }, s.as(s.owner));
    await http("POST", "/relay/workspace-users/remove", { email: ada.email }, s.as(s.owner));
    const stored = await runInDurableObject(s.org, (_i: OrgDO, state) =>
      state.storage.sql.exec<{ detail: string; actor: string | null }>("SELECT detail, actor FROM audit").toArray());
    expect(JSON.stringify(stored)).not.toContain("@");
    expect(stored.some((r) => r.actor === s.owner.userId)).toBe(true);
    const shown = (await http("GET", "/relay/logs?limit=500", undefined, s.as(s.owner))).json as { detail: string; actor: string }[];
    expect(shown.find((e) => e.detail.startsWith("Added"))?.detail).toContain(ada.email);
    expect(shown.find((e) => e.detail.startsWith("Added"))?.actor).toBe(s.owner.email);
    const found = (await http("GET", `/relay/logs?search=${encodeURIComponent(ada.email)}`, undefined, s.as(s.owner))).json as unknown[];
    expect(found.length).toBeGreaterThan(0);
  });
});

describe("people's names", () => {
  const me = (s: Space, who: Who) => http("GET", "/auth/me", undefined, s.as(who));
  const setName = (s: Space, who: Who, body: unknown) => http("PATCH", "/auth/me", body, s.as(who));

  it("are each person's own to set, and show in the people and team lists", async () => {
    const s = await workspace();
    const ada = await join(s, fresh("ada"));
    const changed = await setName(s, ada, { name: "  Ada Lovelace " });
    expect(changed.status).toBe(200);
    expect(changed.json).toMatchObject({ email: ada.email, name: "Ada Lovelace", orchestrator_id: s.orgId, role: "user" });
    expect((await me(s, ada)).json).toMatchObject({ name: "Ada Lovelace" });
    // The owner names themselves; nothing they send names anyone else.
    expect((await setName(s, s.owner, { name: "Grace Hopper", email: ada.email })).json).toMatchObject({ email: s.owner.email, name: "Grace Hopper" });
    expect((await me(s, ada)).json).toMatchObject({ name: "Ada Lovelace" });

    const list = (await http("GET", "/relay/workspace-users", undefined, s.as(s.owner))).json as Json[];
    expect(list).toEqual(expect.arrayContaining([
      expect.objectContaining({ email: ada.email, name: "Ada Lovelace" }), expect.objectContaining({ email: s.owner.email, name: "Grace Hopper" }),
    ]));
    const team = (await http("POST", "/relay/teams", { name: "Eng" }, s.as(s.owner))).json as Json;
    const teamId = String(team["id"]);
    const added = await http("POST", `/relay/teams/${teamId}/members`, { email: ada.email }, s.as(s.owner));
    expect((added.json as Json)["members"]).toEqual([{ email: ada.email, name: "Ada Lovelace", role: "member", clearance: team["level"] }]);
    expect((await http("GET", "/relay/teams", undefined, s.as(s.owner))).json).toEqual([expect.objectContaining({ members: [expect.objectContaining({ name: "Ada Lovelace" })] })]);
    expect((await http("GET", "/relay/teams/tree", undefined, s.as(s.owner))).json)
      .toEqual([expect.objectContaining({ members: [expect.objectContaining({ email: ada.email, name: "Ada Lovelace" })] })]);
  });

  it("are judged: a string of 1 to 80 characters, trimmed, with no control characters", async () => {
    const s = await workspace();
    const refused = async (body: unknown, loc: string[], type: string) => {
      const r = await setName(s, s.owner, body);
      expect(r.status).toBe(422);
      expect(r.json).toEqual({ detail: [expect.objectContaining({ loc, type })] });
    };
    await refused({}, ["body", "name"], "missing");
    await refused({ name: null }, ["body", "name"], "string_type");
    await refused({ name: 7 }, ["body", "name"], "string_type");
    await refused({ name: "   " }, ["body", "name"], "string_too_short");
    await refused({ name: "x".repeat(81) }, ["body", "name"], "string_too_long");
    await refused({ name: "Ada\u0007" }, ["body", "name"], "value_error");
    await refused(["Ada"], ["body"], "dict_type");
    expect((await setName(s, s.owner, { name: "x".repeat(80) })).status).toBe(200);
    expect((await http("PATCH", "/auth/me", { name: "Nobody" })).status).toBe(401);
  });

  it("are sealed where they are kept, and never logged or audited", async () => {
    const logged = vi.spyOn(console, "log");
    const s = await workspace();
    const ada = await join(s, fresh("ada"));
    await setName(s, ada, { name: "Ada Secretname" });
    const invited = fresh("bea");
    await http("POST", "/relay/workspace-users/add", { email: invited, name: "Bea Hiddenname" }, s.as(s.owner));
    const stored = await runInDurableObject(s.org, (_i: OrgDO, state) => ({
      people: state.storage.sql.exec<{ name_enc: string | null }>("SELECT name_enc FROM people").toArray(),
      audit: state.storage.sql.exec("SELECT detail, actor FROM audit").toArray(),
    }));
    expect(stored.people.filter((p) => p.name_enc !== null).every((p) => p.name_enc?.startsWith("v2:"))).toBe(true);
    const account = await runInDurableObject(env.ACCOUNT.getByName(`acct:${ada.userId}`), (_i: unknown, state) =>
      state.storage.sql.exec<{ name_enc: string }>("SELECT name_enc FROM account").one());
    expect(account.name_enc).toMatch(/^v2:/);
    expect(JSON.stringify(logged.mock.calls)).toContain("account_name_changed");
    for (const text of [JSON.stringify(stored), JSON.stringify(account), JSON.stringify(logged.mock.calls)]) {
      expect(text).not.toContain("Secretname");
      expect(text).not.toContain("Hiddenname");
    }
  });

  it("start from the invite while it is pending, and are the invitee's once they accept", async () => {
    const s = await workspace();
    const admin = await join(s, fresh("admin"), "admin");
    const email = fresh("cy");
    expect((await http("POST", "/relay/workspace-users/add", { email, name: 3 }, s.as(s.owner))).status).toBe(422);
    expect((await http("POST", "/relay/workspace-users/add", { email, name: "Cy\n" }, s.as(s.owner))).status).toBe(200);
    expect((await http("POST", "/relay/workspace-users/add", { email, name: "Cy Young" }, s.as(s.owner))).status).toBe(200);
    const listed = async () => ((await http("GET", "/relay/workspace-users", undefined, s.as(s.owner))).json as Json[]).find((u) => u["email"] === email);
    expect(await listed()).toMatchObject({ name: "Cy Young", status: "pending" });
    const invite = mails.filter((m) => m.kind === "invite" && m.to === email).at(-1);
    if (invite?.kind !== "invite") throw new Error("no invite");
    const accepted = await http("POST", "/auth/accept-invite", { token: new URL(invite.joinUrl).searchParams.get("token"), password: "correct horse" });
    const cy: Who = { userId: (await accountByIndex(env.DIRECTORY, await emailIndex(env, email)))?.user_id ?? "", email, epoch: (await claimsOf(String((accepted.json as Json)["token"]))).epoch };
    expect((await me(s, cy)).json).toMatchObject({ name: "Cy Young" });
    // An admin re-adding them changes their role, never their name.
    expect((await http("POST", "/relay/workspace-users/add", { email, role: "user", name: "Renamed" }, s.as(admin))).json).toEqual({ success: true, email });
    expect(await listed()).toMatchObject({ name: "Cy Young", status: "active" });
    await setName(s, cy, { name: "Cyrus" });
    expect(await listed()).toMatchObject({ name: "Cyrus" });
    expect((await me(s, cy)).json).toMatchObject({ name: "Cyrus" });
  });
});

describe("invite links", () => {
  const tokenOf = (url: unknown) => new URL(String(url)).searchParams.get("token") ?? "";

  it("are handed to the inviting admin, the same link the email holds, never cached", async () => {
    const s = await workspace();
    const email = fresh("dee");
    const r = await exports.default.fetch("https://control.internal/relay/workspace-users/add", {
      method: "POST", headers: { "Content-Type": "application/json", ...s.as(s.owner) }, body: JSON.stringify({ email }),
    });
    expect(r.headers.get("Cache-Control")).toBe("no-store");
    const body = await r.json<Json>();
    const invite = mails.find((m) => m.kind === "invite" && m.to === email);
    if (invite?.kind !== "invite") throw new Error("no invite");
    expect(body["invite_url"]).toBe(invite.joinUrl);
    expect(String(body["invite_url"])).toMatch(new RegExp(`^${env.WEB_BASE_URL}/join/${s.orgId}\\?token=`));
    expect(Date.parse(String(body["expires_at"])) - Date.now()).toBeGreaterThan(29 * 24 * 3600 * 1000);
  });

  it("hand back the one valid link, and mint a new one only once none is valid", async () => {
    const logged = vi.spyOn(console, "log");
    const s = await workspace();
    const email = fresh("eve");
    const first = (await http("POST", "/relay/workspace-users/add", { email }, s.as(s.owner))).json as Json;
    mails = [];
    const r = await exports.default.fetch("https://control.internal/relay/workspace-users/invite-link", {
      method: "POST", headers: { "Content-Type": "application/json", ...s.as(s.owner) }, body: JSON.stringify({ email: email.toUpperCase() }),
    });
    expect(r.status).toBe(200);
    expect(r.headers.get("Cache-Control")).toBe("no-store");
    const link = await r.json<Json>();
    // The same link, with its own expiry, and nothing mailed.
    expect(link).toEqual({ invite_url: first["invite_url"], expires_at: first["expires_at"] });
    expect(mails).toEqual([]);
    // A resend mails that same link; re-adding them keeps it too, while updating their role.
    const resent = await http("POST", "/relay/workspace-users/resend-invite", { email }, s.as(s.owner));
    expect(resent).toEqual({ status: 200, json: link });
    expect(mails).toEqual([expect.objectContaining({ kind: "invite", to: email, joinUrl: first["invite_url"] })]);
    const readded = await http("POST", "/relay/workspace-users/add", { email, role: "admin", clearance: "F" }, s.as(s.owner));
    expect(readded.json).toMatchObject({ invite_url: first["invite_url"], expires_at: first["expires_at"] });
    expect(((await http("GET", "/relay/workspace-users", undefined, s.as(s.owner))).json as Json[]).find((u) => u["email"] === email))
      .toMatchObject({ role: "admin", clearance: "F" });
    // The public resend hands out that link as well: still one invite, and it works.
    await http("POST", "/auth/resend-invite", { email });
    expect(mails.at(-1)).toMatchObject({ joinUrl: first["invite_url"] });
    const rows = async () => runInDurableObject(s.org, (_i: OrgDO, state) =>
      state.storage.sql.exec<{ token_hash: string; token_enc: string | null; used: number; expires_at: number }>("SELECT token_hash, token_enc, used, expires_at FROM invites WHERE user_id <> ?", s.owner.userId).toArray());
    expect(await rows()).toHaveLength(1);
    expect((await rows())[0]?.token_enc).toMatch(/^v2:/);
    expect((await rows())[0]?.token_enc).not.toContain(tokenOf(first["invite_url"]).split(".")[1] ?? "-");

    // Expired: its sealed copy goes, and only now is a new link minted.
    await runInDurableObject(s.org, (_i: OrgDO, state) => { state.storage.sql.exec("UPDATE invites SET expires_at = ? WHERE user_id <> ?", Date.now() - 1, s.owner.userId); });
    expect((await http("GET", `/auth/invite-info?token=${encodeURIComponent(tokenOf(first["invite_url"]))}`)).json).toEqual({ detail: "Invite has expired" });
    const renewed = (await http("POST", "/relay/workspace-users/invite-link", { email }, s.as(s.owner))).json as Json;
    expect(renewed["invite_url"]).not.toBe(first["invite_url"]);
    expect(Date.parse(String(renewed["expires_at"]))).toBeGreaterThan(Date.now());
    const after = await rows();
    expect(after).toHaveLength(2);
    expect(after.filter((x) => x.token_enc !== null)).toHaveLength(1);
    expect((await http("POST", "/relay/workspace-users/invite-link", { email }, s.as(s.owner))).json).toEqual(renewed);

    // Used: the sealed copy goes, and there is no link to hand out any more.
    expect((await http("POST", "/auth/accept-invite", { token: tokenOf(renewed["invite_url"]), password: "correct horse" })).status).toBe(200);
    expect((await rows()).every((x) => x.token_enc === null)).toBe(true);
    expect(await http("POST", "/relay/workspace-users/invite-link", { email }, s.as(s.owner)))
      .toEqual({ status: 409, json: { detail: "That person has already accepted their invite." } });
    expect((await http("POST", "/relay/workspace-users/resend-invite", { email }, s.as(s.owner))).status).toBe(409);

    const audit = await runInDurableObject(s.org, (_i: OrgDO, state) => JSON.stringify(state.storage.sql.exec("SELECT action, detail FROM audit").toArray()));
    expect(audit).toContain("workspace_invite_link_copied");
    expect(audit).toContain("workspace_invite_resent");
    // The log is read here (so its silence about the token means something).
    expect(JSON.stringify(logged.mock.calls)).toContain("workspace_invite_link_copied");
    for (const secretUrl of [first["invite_url"], renewed["invite_url"]]) {
      const token = tokenOf(secretUrl);
      expect(audit).not.toContain(token);
      expect(JSON.stringify(logged.mock.calls)).not.toContain(token);
    }
  });

  it("seal the token bound to its invite row: another row's AAD does not open it", async () => {
    const s = await workspace();
    const email = fresh("fay");
    const added = (await http("POST", "/relay/workspace-users/add", { email }, s.as(s.owner))).json as Json;
    const row = await runInDurableObject(s.org, (_i: OrgDO, state) =>
      state.storage.sql.exec<{ token_hash: string; token_enc: string; user_id: string }>("SELECT token_hash, token_enc, user_id FROM invites WHERE used = 0 AND user_id <> ?", s.owner.userId).one());
    // Round trip through the org's keys, at the invite's own row; a different row is refused.
    const opened = await runInDurableObject(s.org, async (_i: OrgDO, state) => {
      const keys = new OrgKeys(state.storage.sql, () => rootFromEnv(env), `org:${s.orgId}`);
      const same = await keys.open(row.token_enc, "invites.token", { row: row.token_hash, subject: row.user_id });
      let other: string;
      try {
        await keys.open(row.token_enc, "invites.token", { row: "0".repeat(64), subject: row.user_id });
        other = "opened";
      } catch {
        other = "refused";
      }
      return { same, other };
    });
    expect(opened).toEqual({ same: tokenOf(added["invite_url"]), other: "refused" });
  });

  it("are an admin's to get, for someone pending in this workspace only", async () => {
    const s = await workspace();
    const user = await join(s, fresh("user"));
    const pending = fresh("pending");
    await http("POST", "/relay/workspace-users/add", { email: pending }, s.as(s.owner));
    expect(await http("POST", "/relay/workspace-users/invite-link", { email: pending }, s.as(user))).toEqual({ status: 403, json: { detail: "Admin role required" } });
    expect((await http("POST", "/relay/workspace-users/resend-invite", { email: pending }, s.as(user))).status).toBe(403);
    expect(await http("POST", "/relay/workspace-users/invite-link", { email: fresh("stranger") }, s.as(s.owner)))
      .toEqual({ status: 404, json: { detail: "That user is not in this workspace." } });
    expect((await http("POST", "/relay/workspace-users/invite-link", { email: user.email }, s.as(s.owner))).status).toBe(409);
    expect((await http("POST", "/relay/workspace-users/invite-link", { email: s.owner.email }, s.as(s.owner))).status).toBe(409);
    expect(await http("POST", "/relay/workspace-users/invite-link", {}, s.as(s.owner))).toEqual({ status: 422, json: { detail: "email is required" } });
    expect((await http("POST", "/relay/workspace-users/invite-link", [], s.as(s.owner))).status).toBe(422);
    // Another workspace's pending person is nobody here.
    const other = await workspace();
    expect((await http("POST", "/relay/workspace-users/invite-link", { email: pending }, other.as(other.owner))).status).toBe(404);
    // The public resend still answers alike, and carries no link.
    expect((await http("POST", "/auth/resend-invite", { email: pending })).json).not.toHaveProperty("invite_url");
  });
});
