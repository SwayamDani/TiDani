// P7: the superadmin plane's entrypoint in control (the admin Worker, behind Access, calls it).

import { createExecutionContext } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { describe, expect, it } from "vitest";
import { AdminApi } from "../src/admin-api.ts";

const api = () => new AdminApi(createExecutionContext(), env);

async function owner() {
  const email = `owner-${crypto.randomUUID().slice(0, 8)}@example.com`;
  const post = (path: string, body: unknown, headers: Record<string, string> = {}) =>
    exports.default.fetch(`https://control.internal${path}`, { method: "POST", headers: { "Content-Type": "application/json", ...headers }, body: JSON.stringify(body) });
  const checkout = await (await post("/billing/checkout", { email, password: "correct horse", plan: "starter" })).json<Record<string, string>>();
  const userId = (await env.DIRECTORY.prepare("SELECT user_id FROM account_index ORDER BY created_at DESC LIMIT 1").first<{ user_id: string }>())?.user_id ?? "";
  await post("/billing/confirm", { subscription_id: checkout["subscription_id"], company_name: "Acme" }, { "X-Swarm-User": userId, "X-Swarm-Epoch": "0" });
  const orgId = (await env.DIRECTORY.prepare("SELECT org_id FROM account_index WHERE user_id = ?").bind(userId).first<{ org_id: string }>())?.org_id ?? "";
  return { email, userId, orgId };
}

describe("the admin plane", () => {
  it("lists orgs and shows one, and finds an account by email", async () => {
    const o = await owner();
    const page = await api().orgs("ops@example.com");
    expect(page.orgs.find((r) => r.org_id === o.orgId)).toMatchObject({ owner_user_id: o.userId, status: "active", plan: "starter", members: 1 });
    expect(await api().org("ops@example.com", o.orgId)).toMatchObject({ name: "Acme", members: 1, nodes: 0, suspended_at: null });
    expect(await api().org("ops@example.com", "nope")).toBeNull();
    expect(await api().account("ops@example.com", o.email.toUpperCase())).toMatchObject({ user_id: o.userId, org_id: o.orgId, status: "active" });
    expect(await api().account("ops@example.com", "nobody@example.com")).toBeNull();
  });

  it("lists the signing keys and rotates early, once", async () => {
    const before = await api().authKeys("ops@example.com");
    expect(before.keys.length).toBeGreaterThan(0);
    expect(Object.keys(before.keys[0] ?? {}).sort()).toEqual(["activated_at", "created_at", "kid", "retiring_at", "state"]);
    expect(await api().rotateAuthKeys("ops@example.com")).toEqual({ staged: true });
    expect(await api().rotateAuthKeys("ops@example.com")).toEqual({ staged: false });
    expect((await api().authKeys("ops@example.com")).keys.map((k) => k["state"])).toContain("next");
  });
});
