// OrgDO.access() against resolve.json, as server/tests/test_resolve_vectors.py pins the server:
// each case seeds its world into a fresh OrgDO's SQLite and asks the object.

import { describe, expect, it } from "vitest";
import { seed, V } from "./worlds.ts";

describe("access", () => {
  it.each(V.cases)("$world: $user — $name", async (c) => {
    const world = V.worlds[c.world as keyof typeof V.worlds];
    const { orgId, org, ids } = await seed(world, [c.user]);
    const access = await org.access(orgId, ids.get(c.user) ?? "");
    expect(Object.fromEntries(access.grants.map((g) => [g.name, g.level]))).toEqual(c.grants);
    const names = new Map(world.nodes.map((n, i) => [ids.get(`node-${String(i)}`), n.name]));
    expect(access.belowFloor.map((nodeId) => names.get(nodeId)).sort()).toEqual(c.below_floor);
    expect(access.epoch).toBe(0);
  });

  it("refuses another org's id", async () => {
    const { org, ids } = await seed(V.worlds.acme, []);
    await expect(Promise.resolve(org.access(crypto.randomUUID(), ids.get("alice") ?? ""))).rejects.toThrow("not this org");
  });
});
