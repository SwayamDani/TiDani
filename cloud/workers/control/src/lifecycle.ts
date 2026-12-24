// Account and workspace deletion across the directory, AccountDO, OrgDO, UserDO and NodeDO:
// the rules of server/src/services/account_lifecycle.py (implementation plan P7.4), over the
// primitives each object keeps.
//
// Deleting is two-phase. An account (and an owner's workspace, with the members it takes
// down) is marked deleted and suspended, kept for the grace period, and then purged. The
// request only marks the account and starts a Workflow; the Workflow does the rest in
// recorded, retried steps, sleeps until the warning and the purge, and at each wake checks
// the deletion still stands (a restore is a state change the Workflow finds, never a call to
// it):
//
//   DeleteAccount    a solo user who deleted themselves, or a member an administrator deleted:
//                    warning (to them, or to whoever deleted them), then the purge
//   DeleteWorkspace  an owner who deleted their workspace: suspend it and take every member
//                    down (each told), the owner's warning, then the purge of everyone in it,
//                    its nodes, its object (crypto-shredding its keys) and its query events
//   Reconcile        nightly: D1's account_index.org_id against each OrgDO's members (§7.3)

import { WorkflowEntrypoint, type WorkflowEvent, type WorkflowStep } from "cloudflare:workers";
import type { Profile } from "./account.ts";
import { type AccountRow, accountById, ns, orgById } from "./directory.ts";
import { log } from "./log.ts";
import { send } from "./mail.ts";

const DEFAULT_GRACE_DAYS = 30;
const DEFAULT_WARNING_DAYS = 7;
export const DAY_MS = 24 * 3600 * 1000;

/** Days a deleted account or workspace is kept (ACCOUNT_DELETION_GRACE_DAYS, default 30). */
export function graceDays(env: Pick<Env, "ACCOUNT_DELETION_GRACE_DAYS">): number {
  const n = Number.parseInt(env.ACCOUNT_DELETION_GRACE_DAYS ?? "", 10);
  return Number.isFinite(n) ? Math.max(0, n) : DEFAULT_GRACE_DAYS;
}

/** Days before the purge the warning goes out (DELETION_WARNING_DAYS, default 7; 0: none), within the grace. */
export function warningDays(env: Pick<Env, "ACCOUNT_DELETION_GRACE_DAYS" | "DELETION_WARNING_DAYS">): number {
  const n = Number.parseInt(env.DELETION_WARNING_DAYS ?? "", 10);
  return Math.min(Number.isFinite(n) ? Math.max(0, n) : DEFAULT_WARNING_DAYS, graceDays(env));
}

/** A refusal the HTTP side answers as the server did: `{detail}` with the status. */
export class Refusal extends Error {
  override name = "Refusal";
  constructor(readonly status: number, readonly detail: string) {
    super(detail);
  }
}

const accountOf = (env: Env, row: Pick<AccountRow, "user_id" | "jurisdiction">) => ns(env.ACCOUNT, row.jurisdiction).getByName(`acct:${row.user_id}`);
const orgOf = (env: Env, orgId: string) => env.ORG.getByName(`org:${orgId}`);

/** The org `userId` owns, if any (org_index.owner_user_id: one per owner). */
async function ownedOrg(env: Env, userId: string): Promise<{ org_id: string; status: string } | null> {
  return env.DIRECTORY.prepare("SELECT org_id, status FROM org_index WHERE owner_user_id = ?").bind(userId).first();
}

/** The workspace the account is in, if it is live (tenancy.workspace_of: a suspended one is invisible). */
export async function workspaceOf(env: Env, row: AccountRow): Promise<string | null> {
  if (row.org_id === null) return null;
  const org = await orgById(env.DIRECTORY, row.org_id);
  return org?.status === "active" ? row.org_id : null;
}

/** "November 25, 2026", as the server's f"{d:%B} {d.day}, {d.year}" wrote it. */
export function purgeDate(ms: number): string {
  const d = new Date(ms);
  return `${d.toLocaleString("en-US", { month: "long", timeZone: "UTC" })} ${String(d.getUTCDate())}, ${String(d.getUTCFullYear())}`;
}

// --- Restore on login -------------------------------------------------------------------------

/**
 * Undo a pending deletion because the person just proved who they are (restore_on_login).
 * Call after the credentials are checked and before a token is issued. True if something was
 * restored. A solo user, or an owner, who deleted themselves is restored, and an owner brings
 * back the workspace and everyone it took down (who are told). Anyone taken down with a
 * workspace, or deleted by an administrator, is refused (403); past the grace period it is as
 * if there were no account (401).
 */
export async function restoreOnLogin(env: Env, row: AccountRow, profile: Profile, now = Date.now()): Promise<boolean> {
  const deletion = profile.deletion;
  if (deletion === null) return false;
  if (now - deletion.at > graceDays(env) * DAY_MS) throw new Refusal(401, "Invalid credentials");
  if (deletion.byUserId !== null) throw new Refusal(403, "This account was deleted by a workspace administrator.");
  if (deletion.viaOrgId !== null) {
    throw new Refusal(403, "This workspace was deleted. Only its owner can restore it, by signing in.");
  }
  await accountOf(env, row).restore(row.user_id);
  await env.DIRECTORY.prepare("UPDATE account_index SET status = 'active' WHERE user_id = ?").bind(row.user_id).run();
  const owned = await ownedOrg(env, row.user_id);
  if (owned !== null && owned.status === "suspended") {
    const { name, members } = await orgOf(env, owned.org_id).resume(owned.org_id, profile.email);
    for (const m of members) {
      const r = await accountById(env.DIRECTORY, m.userId);
      if (r === null) continue;
      const p = await accountOf(env, r).profile(m.userId);
      if (p?.deletion?.viaOrgId !== owned.org_id) continue;
      await accountOf(env, r).restore(m.userId);
      await env.DIRECTORY.prepare("UPDATE account_index SET status = 'active' WHERE user_id = ?").bind(m.userId).run();
    }
    await env.DIRECTORY.prepare("UPDATE org_index SET status = 'active' WHERE org_id = ?").bind(owned.org_id).run();
    for (const m of members) await send(env, { kind: "workspace_restored", to: m.email, workspace: name });
    log("workspace_restored_on_login", { org_id: owned.org_id, members: members.length });
  }
  log("account_restored_on_login", {});
  return true;
}

// --- Deleting --------------------------------------------------------------------------------

/**
 * DELETE /auth/account (soft_delete_account): a solo user or an owner deletes their own
 * account; any other member is refused (403). Every token dies now; the Workflow does the rest.
 */
export async function deleteSelf(env: Env, row: AccountRow, profile: Profile, now = Date.now()): Promise<void> {
  const owned = await ownedOrg(env, row.user_id);
  if (row.org_id !== null && row.org_id !== owned?.org_id) {
    throw new Refusal(403, "Members of a workspace cannot delete their own account. Ask a workspace admin.");
  }
  await accountOf(env, row).markDeleted(row.user_id, { at: now });
  const marked = (await accountOf(env, row).profile(row.user_id))?.deletion;
  if (marked == null) return;
  await env.DIRECTORY.prepare("UPDATE account_index SET status = 'deleted_grace' WHERE user_id = ?").bind(row.user_id).run();
  if (row.org_id !== null) await env.USER.getByName(`user:${row.org_id}:${row.user_id}`).revoke(row.org_id, row.user_id);
  if (owned !== null) {
    await env.DIRECTORY.prepare("UPDATE org_index SET status = 'suspended' WHERE org_id = ?").bind(owned.org_id).run();
    await start(env.DELETE_WORKSPACE, `ws-${owned.org_id}-${String(marked.at)}`, { orgId: owned.org_id, ownerUserId: row.user_id, deletedAt: marked.at });
  } else {
    await start(env.DELETE_ACCOUNT, `acct-${row.user_id}-${String(marked.at)}`, { userId: row.user_id, deletedAt: marked.at });
  }
  log("account_deletion_scheduled", { owner: owned !== null ? 1 : 0 });
}

/** An administrator deleted a member (people.ts): their purge, with the warning to the deleter first. */
export async function memberDeleted(env: Env, userId: string, deletedAt: number): Promise<void> {
  await start(env.DELETE_ACCOUNT, `acct-${userId}-${String(deletedAt)}`, { userId, deletedAt });
}

/** Start a Workflow instance; one that already exists (a retried request) is left to run. */
async function start<P>(workflow: Workflow<P>, id: string, params: P): Promise<void> {
  try {
    await workflow.create({ id, params });
  } catch (err) {
    if (err instanceof Error && /already exists/i.test(err.message)) return;
    throw err;
  }
}

/** Everything held about one person, everywhere: their membership, nodes, history, account and directory rows. */
async function purgeAccount(env: Env, userId: string, orgAlsoGoes = false): Promise<void> {
  const row = await accountById(env.DIRECTORY, userId);
  if (row === null) return;
  if (row.org_id !== null) {
    if (!orgAlsoGoes) {
      const { nodes } = await orgOf(env, row.org_id).forget(row.org_id, userId);
      for (const nodeId of nodes) await env.NODE.getByName(`node:${row.org_id}:${nodeId}`).purge(row.org_id, nodeId);
    }
    await env.USER.getByName(`user:${row.org_id}:${userId}`).purge(row.org_id, userId);
  }
  await accountOf(env, row).purge(userId);
  await env.DIRECTORY.batch([
    env.DIRECTORY.prepare("DELETE FROM subscriptions WHERE user_id = ?").bind(userId),
    env.DIRECTORY.prepare("DELETE FROM drive_links WHERE user_id = ?").bind(userId),
    env.DIRECTORY.prepare("DELETE FROM account_index WHERE user_id = ?").bind(userId),
  ]);
}

/** The step interface the Workflows run on: a recorded step, and a durable sleep until a time. */
export interface LifeStep {
  do<T extends Rpc.Serializable<T>>(name: string, fn: () => Promise<T>): Promise<T>;
  /** A durable wait until `at` (ms since the epoch); now if it has passed. */
  sleepUntil(name: string, at: number): Promise<void>;
}

/** Whether `userId`'s deletion at `deletedAt` still stands (a restore, or a later deletion, ends this run). */
async function stillDeleted(env: Env, userId: string, deletedAt: number): Promise<Profile | null> {
  const row = await accountById(env.DIRECTORY, userId);
  if (row === null) return null;
  const profile = await accountOf(env, row).profile(userId);
  return profile?.deletion?.at === deletedAt ? profile : null;
}

export interface DeleteAccountParams { readonly userId: string; readonly deletedAt: number }

export async function deleteAccount(env: Env, p: DeleteAccountParams, step: LifeStep): Promise<string> {
  const grace = graceDays(env) * DAY_MS;
  const warn = warningDays(env) * DAY_MS;
  const purgeAt = p.deletedAt + grace;
  if (warn > 0) {
    await step.sleepUntil("until the warning", purgeAt - warn);
    const warned = await step.do("warn", async () => {
      const profile = await stillDeleted(env, p.userId, p.deletedAt);
      if (profile === null) return "restored";
      if (profile.deletion?.warnedAt != null) return "warned already";
      const left = Math.max(1, Math.floor((purgeAt - Date.now()) / DAY_MS));
      const row = await accountById(env.DIRECTORY, p.userId);
      if (profile.deletion?.byUserId != null && row?.org_id != null) {
        // A member an administrator deleted: that administrator is told, or the owner if they are gone.
        const about = await orgOf(env, row.org_id).about(row.org_id);
        let to: string | null = null;
        for (const candidate of [profile.deletion.byUserId, about.ownerUserId]) {
          const r = await accountById(env.DIRECTORY, candidate);
          const who = r === null ? null : await accountOf(env, r).profile(candidate);
          if (who != null && who.deletion === null) {
            to = who.email;
            break;
          }
        }
        if (to === null) log("deletion_warning_nobody", {});
        else await send(env, { kind: "member_deletion_warning", to, member: profile.email, workspace: about.name, purgeDate: purgeDate(purgeAt), daysLeft: left });
      } else {
        await send(env, { kind: "account_deletion_warning", to: profile.email, purgeDate: purgeDate(purgeAt), daysLeft: left });
      }
      if (row !== null) await accountOf(env, row).markWarned(p.userId, Date.now());
      return "warned";
    });
    if (warned === "restored") return "restored";
  }
  await step.sleepUntil("until the purge", purgeAt);
  return step.do("purge", async () => {
    if (await stillDeleted(env, p.userId, p.deletedAt) === null) return "restored";
    await purgeAccount(env, p.userId);
    log("account_purged", {});
    return "purged";
  });
}

export interface DeleteWorkspaceParams { readonly orgId: string; readonly ownerUserId: string; readonly deletedAt: number }

export async function deleteWorkspace(env: Env, p: DeleteWorkspaceParams, step: LifeStep): Promise<string> {
  const days = graceDays(env);
  const grace = days * DAY_MS;
  const warn = warningDays(env) * DAY_MS;
  const purgeAt = p.deletedAt + grace;

  const suspended = await step.do("suspend", async () => {
    const owner = await stillDeleted(env, p.ownerUserId, p.deletedAt);
    if (owner === null) return null;
    const { name, members } = await orgOf(env, p.orgId).suspend(p.orgId, p.deletedAt, owner.email, days);
    for (const m of members) {
      const r = await accountById(env.DIRECTORY, m.userId);
      if (r === null) continue;
      await accountOf(env, r).markDeleted(m.userId, { at: p.deletedAt, viaOrgId: p.orgId });
      await env.DIRECTORY.prepare("UPDATE account_index SET status = 'deleted_grace' WHERE user_id = ?").bind(m.userId).run();
      await env.USER.getByName(`user:${p.orgId}:${m.userId}`).revoke(p.orgId, m.userId);
    }
    await env.DIRECTORY.prepare("UPDATE org_index SET status = 'suspended' WHERE org_id = ?").bind(p.orgId).run();
    return { name, by: owner.email, members: members.map((m) => m.email) };
  });
  if (suspended === null) return "restored";
  await step.do("tell the members", async () => {
    for (const to of suspended.members) await send(env, { kind: "workspace_deleted", to, workspace: suspended.name, by: suspended.by, days });
    return suspended.members.length;
  });

  if (warn > 0) {
    await step.sleepUntil("until the warning", purgeAt - warn);
    const warned = await step.do("warn the owner", async () => {
      const owner = await stillDeleted(env, p.ownerUserId, p.deletedAt);
      if (owner === null) return "restored";
      if (owner.deletion?.warnedAt == null) {
        const left = Math.max(1, Math.floor((purgeAt - Date.now()) / DAY_MS));
        await send(env, { kind: "workspace_deletion_warning", to: owner.email, workspace: suspended.name, purgeDate: purgeDate(purgeAt), daysLeft: left });
        const row = await accountById(env.DIRECTORY, p.ownerUserId);
        if (row !== null) await accountOf(env, row).markWarned(p.ownerUserId, Date.now());
      }
      return "warned";
    });
    if (warned === "restored") return "restored";
  }

  await step.sleepUntil("until the purge", purgeAt);
  const roster = await step.do("roster", async () => {
    if (await stillDeleted(env, p.ownerUserId, p.deletedAt) === null) return null;
    const r = await orgOf(env, p.orgId).roster(p.orgId);
    return { members: [...r.members], nodes: [...r.nodes] };
  });
  if (roster === null) return "restored";
  // Everyone in it goes with it (a person belongs to exactly one workspace), then its nodes,
  // its query events, its object, and last its owner.
  for (const userId of roster.members.filter((u) => u !== p.ownerUserId)) {
    await step.do(`purge member ${userId}`, async () => {
      await purgeAccount(env, userId, true);
      return true;
    });
  }
  for (const nodeId of roster.nodes) {
    await step.do(`purge node ${nodeId}`, async () => {
      await env.NODE.getByName(`node:${p.orgId}:${nodeId}`).purge(p.orgId, nodeId);
      return true;
    });
  }
  await step.do("purge query events", async () => {
    let deleted = 0;
    for (;;) {
      const listed = await env.QUERY_EVENTS_BUCKET.list({ prefix: `${p.orgId}/`, limit: 1000 });
      if (listed.objects.length === 0) break;
      await env.QUERY_EVENTS_BUCKET.delete(listed.objects.map((o) => o.key));
      deleted += listed.objects.length;
    }
    return deleted;
  });
  await step.do("purge the org", async () => {
    await orgOf(env, p.orgId).destroy(p.orgId);
    await env.ROUTER.getByName(`router:${p.orgId}`).purge(p.orgId);
    await env.DIRECTORY.prepare("DELETE FROM org_index WHERE org_id = ?").bind(p.orgId).run();
    return true;
  });
  await step.do("purge the owner", async () => {
    await purgeAccount(env, p.ownerUserId, true);
    return true;
  });
  log("workspace_purged", { org_id: p.orgId, members: roster.members.length, nodes: roster.nodes.length });
  return "purged";
}

// --- Reconcile -------------------------------------------------------------------------------

const RECONCILE_PAGE = 100;

/** D1's org_id against each OrgDO's members. Drift should be impossible; this is the proof (RFC 0001 §7.3). */
export async function reconcile(env: Env, step: LifeStep): Promise<{ orgs: number; drifted: number }> {
  let after = "";
  let orgs = 0;
  let drifted = 0;
  for (let page = 1; ; page++) {
    const result = await step.do(`page ${String(page)}`, async () => {
      const rows = (await env.DIRECTORY.prepare("SELECT org_id FROM org_index WHERE org_id > ? AND owner_user_id IS NOT NULL ORDER BY org_id LIMIT ?")
        .bind(after, RECONCILE_PAGE).all<{ org_id: string }>()).results;
      let bad = 0;
      for (const { org_id: orgId } of rows) {
        const listed = (await env.DIRECTORY.prepare("SELECT user_id FROM account_index WHERE org_id = ?").bind(orgId).all<{ user_id: string }>()).results;
        const inDirectory = new Set(listed.map((r) => r.user_id));
        let inOrg: Set<string>;
        try {
          inOrg = new Set((await orgOf(env, orgId).roster(orgId)).members);
        } catch {
          inOrg = new Set();
        }
        const onlyDirectory = [...inDirectory].filter((u) => !inOrg.has(u)).length;
        const onlyOrg = [...inOrg].filter((u) => !inDirectory.has(u)).length;
        if (onlyDirectory + onlyOrg > 0) {
          bad += 1;
          log("reconcile_drift", { org_id: orgId, only_in_directory: onlyDirectory, only_in_org: onlyOrg });
        }
      }
      return { ids: rows.map((r) => r.org_id), bad };
    });
    orgs += result.ids.length;
    drifted += result.bad;
    if (result.ids.length < RECONCILE_PAGE) break;
    after = result.ids.at(-1) ?? after;
  }
  log("reconcile_done", { orgs, drifted });
  return { orgs, drifted };
}

// --- The Workflows ------------------------------------------------------------------------

function steps(step: WorkflowStep): LifeStep {
  return {
    do: <T extends Rpc.Serializable<T>>(name: string, fn: () => Promise<T>) =>
      step.do<T>(name, { retries: { limit: 5, delay: "10 seconds", backoff: "exponential" }, timeout: "1 minute" }, fn),
    sleepUntil: (name, at) => step.sleepUntil(name, Math.max(at, 0)),
  };
}

export class DeleteAccount extends WorkflowEntrypoint<Env, DeleteAccountParams> {
  override async run(event: WorkflowEvent<DeleteAccountParams>, step: WorkflowStep): Promise<string> {
    return deleteAccount(this.env, event.payload, steps(step));
  }
}

export class DeleteWorkspace extends WorkflowEntrypoint<Env, DeleteWorkspaceParams> {
  override async run(event: WorkflowEvent<DeleteWorkspaceParams>, step: WorkflowStep): Promise<string> {
    return deleteWorkspace(this.env, event.payload, steps(step));
  }
}

export class Reconcile extends WorkflowEntrypoint<Env, Record<string, never>> {
  override async run(_event: WorkflowEvent<Record<string, never>>, step: WorkflowStep): Promise<{ orgs: number; drifted: number }> {
    return reconcile(this.env, steps(step));
  }
}
