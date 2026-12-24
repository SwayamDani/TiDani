// P4.8: the node registry is OrgDO's. A node is admitted on the key OrgDO holds, told its
// config by NodeDO from OrgDO, and an admin's removal revokes it.

import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { OrgDO } from "../src/org.ts";
import { account, FakeNode, opened, until } from "./helpers.ts";

afterEach(() => {
  vi.restoreAllMocks();
});

async function orgOnOrgDO() {
  const orgId = crypto.randomUUID();
  const admin = crypto.randomUUID();
  await account(admin);
  const org = env.ORG.getByName(`org:${orgId}`);
  await org.create(orgId, { name: "registry", ownerUserId: crypto.randomUUID() });
  const node = await FakeNode.create(orgId);
  const owner = crypto.randomUUID();
  await runInDurableObject(org, (_i: OrgDO, s) => {
    s.storage.sql.exec("INSERT INTO members (user_id, role, clearance, created_at) VALUES (?, 'user', 'C', 0), (?, 'admin', 'N', 0)", owner, admin);
    s.storage.sql.exec(
      "INSERT INTO nodes (id, name, owner_user_id, scope, floor, status, device_public_key, created_at) VALUES (?, 'laptop', ?, 'company', 'B', 'active', ?, 0)",
      node.id, owner, node.publicKey,
    );
  });
  return { orgId, org, node, admin };
}

describe("an org on OrgDO", () => {
  it("admits its node on OrgDO's key and tells it OrgDO's config", async () => {
    const { orgId, node } = await orgOnOrgDO();
    const end = opened(await node.connect(await node.token()));
    await until(() => end.received.some((f) => f["type"] === "node_config"));
    expect(end.received.find((f) => f["type"] === "node_config")).toEqual({
      type: "node_config", v: 2, node_id: node.id, org_id: orgId, floor: "B", issuer: "swarm-server",
    });
    // Its manifest version is NodeDO's own, sent at connect: 0 here.
    expect(end.received.filter((f) => f["type"] === "manifest_version")).toEqual([{ type: "manifest_version", v: 2, version: 0 }]);
  });

  it("revokes a node an admin removes: its socket closes, and it can't come back", async () => {
    const { orgId, org, node, admin } = await orgOnOrgDO();
    const end = opened(await node.connect(await node.token()));
    await until(() => end.received.length > 0);
    const response = await exports.default.fetch("https://control.internal/relay/nodes/laptop/remove", {
      method: "POST", headers: { "X-Swarm-User": admin, "X-Swarm-Org": orgId, "X-Swarm-Email": "admin@x.test", "X-Swarm-Epoch": "0" },
    });
    expect(await response.json()).toEqual({ success: true, notified: true });
    expect(end.received.some((f) => f["type"] === "deregister")).toBe(true);
    await runDurableObjectAlarm(org);
    await until(() => end.closed !== null);
    expect(end.closed?.code).toBe(4003);
    expect((await node.connect(await node.token())).status).toBe(403);
  });

  it("refuses a node whose owner has left the workspace", async () => {
    const { org, node } = await orgOnOrgDO();
    await runInDurableObject(org, (_i: OrgDO, s) => s.storage.sql.exec("DELETE FROM members WHERE role = 'user'"));
    expect((await node.connect(await node.token())).status).toBe(403);
  });
});
