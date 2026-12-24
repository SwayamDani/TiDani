// The superadmin plane's side in control (implementation plan P7, step 8): a named entrypoint
// only the admin Worker binds (its service binding names `AdminApi`), the admin Worker itself
// sitting behind Cloudflare Access. It replaces the server's /admin/*: the orgs and an
// account's directory row for support, the access tokens' signing keys and an early rotation,
// and the reconciler on demand. Service credentials and the platform grant keys are gone with
// the orchestrator and the server; /admin/login with Access.
//
// Nothing here reads anyone's data: no history, no rules, no sealed value. Every call names the
// operator (Access's identity), and is logged as the platform's own audit (RFC 0001 §13.3).

import { WorkerEntrypoint } from "cloudflare:workers";
import { accountByIndex, emailIndex, type OrgRow } from "./directory.ts";
import { log } from "./log.ts";
import { PLATFORM_NAME } from "./platform.ts";

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const PAGE = 100;

function audit(operator: string, action: string, fields: Record<string, unknown> = {}): void {
  log("platform_audit", { operator, action, ...fields });
}

export class AdminApi extends WorkerEntrypoint<Env> {
  /** The orgs, by id, a page at a time (after the last id seen). */
  async orgs(operator: string, after = ""): Promise<{ orgs: (OrgRow & { flags: string; members: number })[]; next: string | null }> {
    audit(operator, "orgs.list");
    const rows = (await this.env.DIRECTORY.prepare(
      "SELECT o.org_id, o.owner_user_id, o.jurisdiction, o.status, o.plan, o.flags, (SELECT count(*) FROM account_index a WHERE a.org_id = o.org_id) AS members"
      + " FROM org_index o WHERE o.org_id > ? ORDER BY o.org_id LIMIT ?",
    ).bind(after, PAGE).all<OrgRow & { flags: string; members: number }>()).results;
    return { orgs: rows, next: rows.length === PAGE ? (rows.at(-1)?.org_id ?? null) : null };
  }

  /** One org: its directory row, its name and owner, and how many people and nodes it has. */
  async org(operator: string, orgId: string): Promise<Record<string, unknown> | null> {
    if (!UUID.test(orgId)) return null;
    audit(operator, "orgs.get", { org_id: orgId });
    const row = await this.env.DIRECTORY.prepare("SELECT org_id, owner_user_id, jurisdiction, status, plan, flags FROM org_index WHERE org_id = ?").bind(orgId).first();
    if (row === null) return null;
    const stub = this.env.ORG.getByName(`org:${orgId}`);
    try {
      const about = await stub.about(orgId);
      const roster = await stub.roster(orgId);
      return { ...row, name: about.name, members: roster.members.length, nodes: roster.nodes.length, suspended_at: await stub.suspendedAt(orgId) };
    } catch {
      // In the directory, not (or no longer) an object: say so rather than fail.
      return { ...row, name: null, members: 0, nodes: 0, suspended_at: null };
    }
  }

  /** An account's directory row, found by email, for support. The email itself is never logged. */
  async account(operator: string, email: string): Promise<Record<string, unknown> | null> {
    audit(operator, "accounts.lookup");
    const row = await accountByIndex(this.env.DIRECTORY, await emailIndex(this.env, email));
    return row === null ? null : { ...row };
  }

  /** The access tokens' signing keys: ids, states and times. */
  async authKeys(operator: string): Promise<{ keys: Record<string, unknown>[] }> {
    audit(operator, "auth_keys.list");
    return { keys: (await this.env.PLATFORM.getByName(PLATFORM_NAME).keys()).map((k) => ({ ...k })) };
  }

  /** Rotate the signing key early: a successor staged now, promoted once every verifier has it. */
  async rotateAuthKeys(operator: string): Promise<{ staged: boolean }> {
    audit(operator, "auth_keys.rotate");
    return { staged: await this.env.PLATFORM.getByName(PLATFORM_NAME).rotate() };
  }

  /**
   * Rotate a workspace's routing key now (RFC 0002 §9.3): a new key and id; the router stops
   * reading filters under the old one, and every node is sent the new key and rebuilds its
   * filters. For a suspected leak of the key, or of the filters with it. Answers the new id only.
   */
  async rotateRoutingKey(operator: string, orgId: string): Promise<{ key_id: string } | null> {
    if (!UUID.test(orgId)) return null;
    const row = await this.env.DIRECTORY.prepare("SELECT org_id FROM org_index WHERE org_id = ?").bind(orgId).first();
    if (row === null) return null;
    audit(operator, "routing_key.rotate", { org_id: orgId });
    const { keyId } = await this.env.ORG.getByName(`org:${orgId}`).rotateRoutingKey(orgId, "platform_operator");
    return { key_id: keyId };
  }

  /** Run the reconciler now, rather than wait for the night. */
  async reconcile(operator: string): Promise<{ instance: string }> {
    audit(operator, "reconcile.start");
    const instance = await this.env.RECONCILE.create({ id: `reconcile-${String(Date.now())}`, params: {} });
    return { instance: instance.id };
  }
}
