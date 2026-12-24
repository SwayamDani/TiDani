// Adding, deleting and restoring a person in a workspace (implementation plan P7), and the
// invite links that come with adding them: the server's workspace-users handlers, invites
// and delete_user / cancel_user_deletion, across the three places that hold a person now.
//
//   OrgDO      their membership, role and clearance, their sealed email, the invites
//   AccountDO  the account, its epoch and its deletion state
//   D1         account_index.org_id: the authority for "one org per person" (RFC 0001 §7.1)
//
// Each flow is a saga (§7.3): OrgDO checks the caller first, before anything is written; the
// account side changes; then OrgDO records it. Adding compares-and-sets the directory's
// org_id, and undoes it if OrgDO then fails.

import {
  type AccountRow, accountById, accountByIndex, emailIndex, indexAccount, type Jurisdiction, orgById,
} from "../directory.ts";
import { sha256Hex } from "../handoff.ts";
import { graceDays, memberDeleted } from "../lifecycle.ts";
import { log } from "../log.ts";
import { send } from "../mail.ts";
import type { PeopleOp } from "../org.ts";
import { betaAllows, betaRefusal } from "./beta.ts";
import { accountOf, detail, dictBody, nameField, tokens, unprocessable, UUID } from "./common.ts";
import { planLimitRefusal, workspaceLimits } from "./plan-limits.ts";
import { MAX_PASSWORD_LENGTH } from "./routes.ts";
import { asWebSession } from "./web-session.ts";

const NEW_ACCOUNT_JURISDICTION: Jurisdiction = "default";
const ADD = /^\/relay\/(?:(?:users|workspace-users)\/(add|remove|restore)|workspace-users\/(invite-link|resend-invite))$/;
const INVITE_GONE = "Invite not found or already used";
const RESEND_GENERIC = { success: true, detail: "If that email has a pending invite, a new activation link has been sent." };

export function isPeopleRoute(method: string, path: string): boolean {
  return method === "POST" && ADD.test(path);
}

export function isInviteRoute(method: string, path: string): boolean {
  return (method === "GET" && path === "/auth/invite-info")
    || (method === "POST" && (path === "/auth/accept-invite" || path === "/auth/resend-invite"));
}

type Caller = { userId: string; email: string };

class Answer extends Error {
  constructor(readonly response: Response) {
    super("answered");
  }
}

/** One step on the org's OrgDO; a refusal is the answer. */
async function step(env: Env, orgId: string, caller: Caller, op: PeopleOp): Promise<unknown> {
  const result = await env.ORG.getByName(`org:${orgId}`).people(orgId, caller, op);
  if (result.status !== 200) throw new Answer(new Response(result.json, { status: result.status, headers: { "Content-Type": "application/json" } }));
  return JSON.parse(result.json) as unknown;
}

export async function handlePeople(request: Request, env: Env): Promise<Response> {
  const caller = { userId: request.headers.get("X-Swarm-User") ?? "", email: request.headers.get("X-Swarm-Email") ?? "" };
  const orgId = (request.headers.get("X-Swarm-Org") ?? "").toLowerCase();
  if (!UUID.test(caller.userId)) return detail(401, "Not authenticated");
  if (!UUID.test(orgId)) return detail(404, "No orchestrator registered for this account");
  const body = await dictBody(request);
  if (body instanceof Response) return body;
  const m = ADD.exec(new URL(request.url).pathname);
  const action = m?.[1] ?? m?.[2];
  try {
    if (action === "add") return await add(env, orgId, caller, body);
    if (action === "remove") return await remove(env, orgId, caller, body);
    if (action === "invite-link" || action === "resend-invite") return await inviteLink(env, orgId, caller, body, action === "resend-invite");
    return await restore(env, orgId, caller, body);
  } catch (err) {
    if (err instanceof Answer) return err.response;
    throw err;
  }
}

/**
 * POST /relay/workspace-users/add: invite someone (or update a member's role and clearance).
 * An optional `name` is the invitee's first name for their account, while it is still the
 * invite's placeholder; once they have accepted, their name is theirs alone to change. A
 * pending person's answer carries their invite link for the admin to copy.
 */
async function add(env: Env, orgId: string, caller: Caller, body: Record<string, unknown>): Promise<Response> {
  const name = nameField(body, false);
  if (name instanceof Response) return name;
  const limit = (await workspaceLimits(env, orgId)).people;
  const asked = await step(env, orgId, caller, { op: "checkAdd", body, limit }) as { email: string; role: "admin" | "user"; clearance: string; room: boolean };
  // The closed beta: nobody off the list is given an account, an invite or a mail.
  if (!betaAllows(env, asked.email)) return betaRefusal();
  // The plan's limit, before any account is made; OrgDO checks it again as it adds them.
  if (!asked.room && limit !== null) return planLimitRefusal("people", limit);
  const bidx = await emailIndex(env, asked.email);
  let row = await accountByIndex(env.DIRECTORY, bidx);
  if (row === null) {
    // The invitee's account, with no password yet: the invite link sets one.
    const fresh: AccountRow = { user_id: crypto.randomUUID(), jurisdiction: NEW_ACCOUNT_JURISDICTION, org_id: null, status: "active" };
    await accountOf(env, fresh).create(fresh.user_id, { email: asked.email, emailBidx: bidx, provider: "password" });
    if (await indexAccount(env.DIRECTORY, { bidx, userId: fresh.user_id, jurisdiction: fresh.jurisdiction })) {
      row = fresh;
    } else {
      await accountOf(env, fresh).purge(fresh.user_id);
      row = await accountByIndex(env.DIRECTORY, bidx);
      if (row === null) return detail(409, "That person already belongs to another workspace.");
    }
  }
  // One org per person (§7.1): set it only if it is unset or already this org.
  const owned = await env.DIRECTORY.prepare("SELECT org_id FROM org_index WHERE owner_user_id = ? AND org_id <> ?").bind(row.user_id, orgId).first();
  const joined = owned === null && (await env.DIRECTORY.prepare(
    "UPDATE account_index SET org_id = ? WHERE user_id = ? AND (org_id IS NULL OR org_id = ?)",
  ).bind(orgId, row.user_id, orgId).run()).meta.changes === 1;
  if (!joined) return detail(409, "That person already belongs to another workspace.");
  let profile = await accountOf(env, row).profile(row.user_id);
  const pending = !(profile?.activated ?? false);
  if (name !== null && pending && profile !== null && profile.name !== name) {
    await accountOf(env, row).setName(row.user_id, name);
    profile = { ...profile, name };
  }
  let token: string;
  let expiresAt: number;
  try {
    ({ token, expires_at: expiresAt } = await step(env, orgId, caller, {
      op: "add",
      limit,
      person: { userId: row.user_id, email: asked.email, name: profile?.name ?? null, role: asked.role, clearance: asked.clearance, activated: !pending },
    }) as { token: string; expires_at: number });
  } catch (err) {
    // OrgDO did not take them: the directory must not say they are in it.
    if (row.org_id === null) {
      await env.DIRECTORY.prepare("UPDATE account_index SET org_id = NULL WHERE user_id = ? AND org_id = ?").bind(row.user_id, orgId).run();
    }
    throw err;
  }
  const about = await env.ORG.getByName(`org:${orgId}`).about(orgId);
  await send(env, { kind: "invite", to: asked.email, workspace: about.name || "your workspace", joinUrl: joinUrl(env, orgId, token) });
  log("workspace_member_added", { org_id: orgId });
  if (!pending) return Response.json({ success: true, email: asked.email });
  return secret({ success: true, email: asked.email, invite_url: joinUrl(env, orgId, token), expires_at: new Date(expiresAt).toISOString() });
}

/** An answer holding an invite link: a secret, so nothing between keeps a copy. */
function secret(body: Record<string, unknown>): Response {
  return Response.json(body, { headers: { "Cache-Control": "no-store" } });
}

/**
 * POST /relay/workspace-users/invite-link {email} (and /resend-invite, which mails it too): a
 * fresh link for a pending member, for the admin to copy; their earlier links stop working.
 * Admins only; 404 for someone not in the workspace, 409 for someone who already accepted.
 */
async function inviteLink(env: Env, orgId: string, caller: Caller, body: Record<string, unknown>, resend: boolean): Promise<Response> {
  const email = emailOf(body);
  // The closed beta: no link minted or mailed for anyone off the list.
  if (!betaAllows(env, email)) return betaRefusal();
  const minted = await step(env, orgId, caller, { op: "inviteLink", email, resend }) as { token: string; expires_at: number; workspace: string };
  const url = joinUrl(env, orgId, minted.token);
  if (resend) await send(env, { kind: "invite", to: email, workspace: minted.workspace || "your workspace", joinUrl: url });
  log(resend ? "workspace_invite_resent" : "workspace_invite_link_copied", { org_id: orgId });
  return secret({ invite_url: url, expires_at: new Date(minted.expires_at).toISOString() });
}

function joinUrl(env: Env, orgId: string, token: string): string {
  return `${env.WEB_BASE_URL.replace(/\/+$/, "")}/join/${orgId}?token=${encodeURIComponent(token)}`;
}

function emailOf(body: Record<string, unknown>): string {
  const v = body["email"];
  const email = typeof v === "string" ? v.trim().toLowerCase() : "";
  if (email === "") throw new Answer(detail(422, "email is required"));
  return email;
}

/** POST /relay/workspace-users/remove: delete a member's account (account_lifecycle.delete_user). */
async function remove(env: Env, orgId: string, caller: Caller, body: Record<string, unknown>): Promise<Response> {
  const email = emailOf(body);
  const { userId } = await step(env, orgId, caller, { op: "checkDelete", email }) as { userId: string };
  const row = await accountById(env.DIRECTORY, userId);
  if (row === null) return detail(404, "That user is not in this workspace.");
  const at = Date.now();
  const marked = await accountOf(env, row).markDeleted(userId, { at, byUserId: caller.userId });
  if (!marked.changed) return detail(404, "That user is not in this workspace.");
  await env.DIRECTORY.prepare("UPDATE account_index SET status = 'deleted_grace' WHERE user_id = ?").bind(userId).run();
  const days = graceDays(env);
  await step(env, orgId, caller, { op: "deleted", userId, at, days });
  await env.USER.getByName(`user:${orgId}:${userId}`).revoke(orgId, userId);
  // The warning to whoever deleted them, then the purge, unless someone cancels it first.
  const deletion = (await accountOf(env, row).profile(userId))?.deletion;
  if (deletion != null) await memberDeleted(env, userId, deletion.at);
  const about = await env.ORG.getByName(`org:${orgId}`).about(orgId);
  await send(env, { kind: "member_removed", to: email, workspace: about.name });
  log("workspace_member_deleted", { org_id: orgId });
  return Response.json({ success: true, email });
}

/** POST /relay/workspace-users/restore: cancel an administrator's deletion (cancel_user_deletion). */
async function restore(env: Env, orgId: string, caller: Caller, body: Record<string, unknown>): Promise<Response> {
  const email = emailOf(body);
  const limit = (await workspaceLimits(env, orgId)).people;
  const { userId } = await step(env, orgId, caller, { op: "checkRestore", email, limit }) as { userId: string };
  const row = await accountById(env.DIRECTORY, userId);
  if (row === null) return detail(404, "There is no pending deletion for that user.");
  await accountOf(env, row).restore(userId);
  await env.DIRECTORY.prepare("UPDATE account_index SET status = 'active' WHERE user_id = ?").bind(userId).run();
  await step(env, orgId, caller, { op: "restored", userId });
  log("workspace_member_deletion_cancelled", { org_id: orgId });
  return Response.json({ success: true, email });
}

// --- Invites ------------------------------------------------------------------------------

/** The org an invite token names (`{org_id}.{secret}`), if it is live, with the invite. */
async function inviteOf(env: Env, token: string): Promise<{ orgId: string; hash: string; userId: string; email: string; orgName: string } | Response> {
  const orgId = token.split(".")[0] ?? "";
  if (!UUID.test(orgId)) return detail(404, INVITE_GONE);
  const org = await orgById(env.DIRECTORY, orgId);
  if (org === null || org.status !== "active") return detail(404, INVITE_GONE);
  const hash = await sha256Hex(token);
  const invite = await env.ORG.getByName(`org:${orgId}`).invite(orgId, hash);
  if (invite === null || invite.used) return detail(404, INVITE_GONE);
  if (invite.expired) return detail(404, "Invite has expired");
  return { orgId, hash, userId: invite.userId, email: invite.email, orgName: invite.orgName };
}

export async function handleInvite(request: Request, env: Env): Promise<Response> {
  const url = new URL(request.url);
  if (url.pathname === "/auth/invite-info") {
    const token = url.searchParams.get("token");
    if (token === null) return unprocessable(["query", "token"], "Field required", "missing");
    const invite = await inviteOf(env, token);
    if (invite instanceof Response) return invite;
    return Response.json({ email: invite.email, orchestrator_name: invite.orgName });
  }
  const body = await dictBody(request);
  if (body instanceof Response) return body;
  // Accepting signs them in: for the website, its refresh token goes in its cookie.
  if (url.pathname === "/auth/accept-invite") return asWebSession(request, await accept(env, body));
  return resend(env, body);
}

/** POST /auth/accept-invite {token, password}: spend the invite, set the password, sign in. */
async function accept(env: Env, body: Record<string, unknown>): Promise<Response> {
  for (const field of ["token", "password"]) {
    if (!(field in body)) return unprocessable(["body", field], "Field required", "missing");
    if (typeof body[field] !== "string") return unprocessable(["body", field], "Input should be a valid string", "string_type");
  }
  const token = body["token"] as string;
  const password = body["password"] as string;
  if (password.length > MAX_PASSWORD_LENGTH) {
    return unprocessable(["body", "password"], `String should have at most ${String(MAX_PASSWORD_LENGTH)} characters`, "string_too_long");
  }
  const invite = await inviteOf(env, token);
  if (invite instanceof Response) return invite;
  // The closed beta: the invite is left unspent, the password unset.
  if (!betaAllows(env, invite.email)) return betaRefusal();
  if (password.length < 8) return detail(422, "Password too short");
  const row = await accountById(env.DIRECTORY, invite.userId);
  if (row === null) return detail(404, INVITE_GONE);
  if (!await env.ORG.getByName(`org:${invite.orgId}`).useInvite(invite.orgId, invite.hash)) return detail(404, INVITE_GONE);
  const stub = accountOf(env, row);
  const set = await stub.setPassword(row.user_id, password);
  if (!set.ok) return detail(404, INVITE_GONE);
  log("auth_invite_accepted", { org_id: invite.orgId });
  return tokens(env, row, invite.email, set.epoch);
}

/** POST /auth/resend-invite {email}: a new link for an invite still pending; the same answer either way. */
async function resend(env: Env, body: Record<string, unknown>): Promise<Response> {
  const email = typeof body["email"] === "string" ? body["email"].trim().toLowerCase() : "";
  if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) return unprocessable(["body", "email"], "value is not a valid email address", "value_error");
  // Outside the closed beta: no link is sent, and the answer is the same.
  if (!betaAllows(env, email)) return Response.json(RESEND_GENERIC);
  const row = await accountByIndex(env.DIRECTORY, await emailIndex(env, email));
  if (row === null || row.org_id === null) return Response.json(RESEND_GENERIC);
  const profile = await accountOf(env, row).profile(row.user_id);
  if (profile === null || profile.hasPassword) return Response.json(RESEND_GENERIC);
  const fresh = await env.ORG.getByName(`org:${row.org_id}`).newInvite(row.org_id, row.user_id);
  if (fresh !== null) await send(env, { kind: "invite", to: email, workspace: fresh.orgName || "your workspace", joinUrl: joinUrl(env, row.org_id, fresh.token) });
  return Response.json(RESEND_GENERIC);
}
