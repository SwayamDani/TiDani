// Provision (implementation plan P7.4): a workspace born on its objects, when its owner's
// subscription is confirmed: the server's _provision_cloud_org and _grant_owner_admin, as a
// Workflow so every step is recorded and a crash resumes where it stopped. Each step is
// idempotent, and the instance is named by the subscription, so a confirm sent twice runs
// it once.
//
//   1 org        the workspace's id: the one the owner already has, or a new one
//   2 directory  org_index: owner, jurisdiction, plan, and its objects' flags
//   3 object     OrgDO made the org's, named, owned
//   4 join       account_index.org_id set to it (one org per person, §7.1)
//   5 seat       the owner a member: admin at ZZ, their email sealed in OrgDO
//
// There is no payment step: the server's confirm verified none (its "STUB"), and Stripe is
// not wired to anything. When it is, the payment's check is a step before 1.

import { WorkflowEntrypoint, type WorkflowEvent, type WorkflowStep } from "cloudflare:workers";
import { NonRetryableError } from "cloudflare:workflows";
import { accountById, ns } from "./directory.ts";
import { log } from "./log.ts";

export interface ProvisionParams {
  readonly subscriptionId: string;
  readonly userId: string;
  readonly plan: string;
  readonly companyName: string | null;
}

/** Every org is born on the objects: nodes on NodeDO, the org on OrgDO, questions on QueryDO. */
export const NATIVE_FLAGS = JSON.stringify({ nodes: "nodedo", org: "orgdo", chat: "querydo" });

export interface ProvisionStep {
  do<T extends Rpc.Serializable<T>>(name: string, fn: () => Promise<T>): Promise<T>;
}

export async function provision(env: Env, p: ProvisionParams, step: ProvisionStep): Promise<{ orgId: string }> {
  const name = (p.companyName ?? "").trim() || "Cloud Orchestrator";
  const orgId = await step.do("org", async () => {
    const owned = await env.DIRECTORY.prepare("SELECT org_id FROM org_index WHERE owner_user_id = ?").bind(p.userId).first<{ org_id: string }>();
    return owned?.org_id ?? crypto.randomUUID();
  });
  await step.do("directory", async () => {
    const row = await accountById(env.DIRECTORY, p.userId);
    if (row === null) throw new NonRetryableError("no account");
    await env.DIRECTORY.prepare(
      "INSERT INTO org_index (org_id, flags, owner_user_id, jurisdiction, status, plan) VALUES (?, ?, ?, ?, 'active', ?)"
      + " ON CONFLICT (org_id) DO UPDATE SET plan = excluded.plan",
    ).bind(orgId, NATIVE_FLAGS, p.userId, row.jurisdiction, p.plan).run();
    return true;
  });
  await step.do("object", async () => {
    await env.ORG.getByName(`org:${orgId}`).create(orgId, { name, ownerUserId: p.userId });
    return true;
  });
  await step.do("join", async () => {
    const joined = await env.DIRECTORY.prepare(
      "UPDATE account_index SET org_id = ? WHERE user_id = ? AND (org_id IS NULL OR org_id = ?)",
    ).bind(orgId, p.userId, orgId).run();
    if (joined.meta.changes !== 1) throw new NonRetryableError("the owner belongs to another workspace");
    return true;
  });
  await step.do("seat", async () => {
    const row = await accountById(env.DIRECTORY, p.userId);
    const profile = row === null ? null : await ns(env.ACCOUNT, row.jurisdiction).getByName(`acct:${p.userId}`).profile(p.userId);
    if (profile === null) throw new NonRetryableError("no account");
    await env.ORG.getByName(`org:${orgId}`).seatOwner(orgId, { userId: p.userId, email: profile.email, name: profile.name });
    return true;
  });
  log("workspace_provisioned", { org_id: orgId });
  return { orgId };
}

export class Provision extends WorkflowEntrypoint<Env, ProvisionParams> {
  override async run(event: WorkflowEvent<ProvisionParams>, step: WorkflowStep): Promise<{ orgId: string }> {
    return provision(this.env, event.payload, {
      do: <T extends Rpc.Serializable<T>>(name: string, fn: () => Promise<T>) =>
        step.do<T>(name, { retries: { limit: 3, delay: "1 second", backoff: "exponential" }, timeout: "30 seconds" }, fn),
    });
  }
}

/** How long confirm waits for its workspace before telling the client to try again. */
const WAIT_MS = 20_000;

/** Start (or find) the subscription's Provision and wait for it: the org's id, or null if it is still running. */
export async function provisionAndWait(env: Env, params: ProvisionParams): Promise<string | null> {
  const id = `prov-${params.subscriptionId}`;
  let instance: WorkflowInstance;
  try {
    instance = await env.PROVISION.create({ id, params });
  } catch (err) {
    if (!(err instanceof Error && /already exists/i.test(err.message))) throw err;
    instance = await env.PROVISION.get(id);
  }
  const end = Date.now() + WAIT_MS;
  for (let wait = 25; Date.now() < end; wait = Math.min(wait * 2, 500)) {
    const status = await instance.status();
    if (status.status === "complete") return (status.output as { orgId: string }).orgId;
    if (status.status === "errored" || status.status === "terminated") {
      log("provision_failed", { status: status.status });
      throw new Error(`provisioning ${status.status}`);
    }
    await new Promise((resolve) => setTimeout(resolve, wait));
  }
  return null;
}
