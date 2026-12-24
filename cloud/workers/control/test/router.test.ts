// RouterDO (P8.1): a rebuildable copy of the routing metadata, kept current by the outboxes.

import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { describe, expect, it, vi } from "vitest";
import type { OrgDO } from "../src/org.ts";
import type { RouterDO } from "../src/router.ts";
import { GATE_WINDOW, MAX_PENDING_DESCRIPTIONS, STEPS } from "../src/router.ts";
import { migrate } from "../src/schema.ts";
import { wilsonLower } from "@swarm/router";
import { account, FakeNode, opened, until } from "./helpers.ts";

const metadata = (seq: number, nodes: unknown[], teams: unknown[] = [], mode = "off") =>
  ({ source: "org:a", seq, kind: "routing_metadata", payload: { mode, nodes, teams } });

function router(orgId = crypto.randomUUID()) {
  return { orgId, stub: env.ROUTER.getByName(`router:${orgId}`) };
}

const PROFILE = { type: "node_profile", v: 2, model: "m", dimension: 4, bands: [{ lo: "A", hi: "B", centroids: ["AAAAAA"] }] };

describe("the copy", () => {
  it("takes OrgDO's picture whole: what's gone from it goes from here, profile and all", async () => {
    const { orgId, stub } = router();
    const [a, b] = [crypto.randomUUID(), crypto.randomUUID()];
    await stub.apply(orgId, metadata(1, [{ id: a, teams: ["t"], description: "" }, { id: b, teams: [], description: "" }]));
    await stub.apply(orgId, { source: `node:${orgId}:${b}`, seq: 1, kind: "node_profile", payload: { nodeId: b, frame: PROFILE } });
    expect((await stub.node(orgId, b))?.profile).toEqual(PROFILE);
    expect((await stub.node(orgId, a))?.teams).toEqual(["t"]);
    await stub.apply(orgId, metadata(2, [{ id: a, teams: [], description: "" }]));
    expect(await stub.node(orgId, b)).toBeNull();
    expect((await stub.node(orgId, a))?.teams).toEqual([]);
  });

  it("forgets a removed node's history, and a frame still on its way can't bring it back", async () => {
    const { orgId, stub } = router();
    const a = crypto.randomUUID();
    const frame = (seq: number) => ({ source: `node:${orgId}:${a}`, seq, kind: "node_profile", payload: { nodeId: a, frame: PROFILE } });
    await stub.apply(orgId, metadata(1, [{ id: a, teams: [], description: "" }]));
    await stub.apply(orgId, frame(1));
    await runInDurableObject(stub, (_i: RouterDO, s) => {
      s.storage.sql.exec("INSERT INTO evidence (node_id, cluster, team, cited) VALUES (?, 0, 't', 1)", a);
      s.storage.sql.exec("INSERT INTO timing (node_id, on_time) VALUES (?, 1)", a);
    });
    await stub.apply(orgId, metadata(2, []));
    await stub.apply(orgId, frame(2));
    expect(await stub.node(orgId, a)).toBeNull();
    expect((await stub.status(orgId)).profiled).toBe(0);
    await runInDurableObject(stub, (_i: RouterDO, s) => {
      expect(s.storage.sql.exec("SELECT count(*) AS n FROM evidence").one()).toEqual({ n: 0 });
      expect(s.storage.sql.exec("SELECT count(*) AS n FROM timing").one()).toEqual({ n: 0 });
    });
    // Back in OrgDO's picture, it is a node like any other.
    await stub.apply(orgId, metadata(3, [{ id: a, teams: [], description: "" }]));
    await stub.apply(orgId, frame(3));
    expect((await stub.node(orgId, a))?.profile).toEqual(PROFILE);
  });

  it("keeps a node's profile when OrgDO's picture changes around it", async () => {
    const { orgId, stub } = router();
    const a = crypto.randomUUID();
    await stub.apply(orgId, { source: `node:${orgId}:${a}`, seq: 1, kind: "node_profile", payload: { nodeId: a, frame: PROFILE } });
    await stub.apply(orgId, metadata(1, [{ id: a, teams: ["t"], description: "" }]));
    expect((await stub.node(orgId, a))?.profile).toEqual(PROFILE);
  });

  it("applies a redelivery once, and an older effect not at all", async () => {
    const { orgId, stub } = router();
    const a = crypto.randomUUID();
    await stub.apply(orgId, metadata(2, [{ id: a, teams: ["new"], description: "" }]));
    await stub.apply(orgId, metadata(1, [{ id: a, teams: ["old"], description: "" }]));
    expect((await stub.node(orgId, a))?.teams).toEqual(["new"]);
  });

  it("keeps sources apart: a node's seq says nothing of OrgDO's", async () => {
    const { orgId, stub } = router();
    const a = crypto.randomUUID();
    await stub.apply(orgId, metadata(5, [{ id: a, teams: [], description: "" }]));
    await stub.apply(orgId, { source: `node:${orgId}:${a}`, seq: 1, kind: "node_profile", payload: { nodeId: a, frame: PROFILE } });
    expect((await stub.node(orgId, a))?.profile).toEqual(PROFILE);
  });
});

describe("written descriptions", () => {
  it("asks for an embedding once per change, and drops a description taken away", async () => {
    const { orgId, stub } = router();
    const a = crypto.randomUUID();
    const owner = `node:${a}`;
    await stub.apply(orgId, metadata(1, [{ id: a, teams: [], description: "finance" }], [{ id: "t", description: "" }]));
    expect(await stub.pendingDescriptions(orgId)).toEqual([{ owner, text: "finance" }]);
    await stub.saveDescriptions(orgId, [{ owner, text: "finance", vector: [1, 0] }]);
    expect(await stub.pendingDescriptions(orgId)).toEqual([]);
    await stub.apply(orgId, metadata(2, [{ id: a, teams: ["x"], description: "finance" }]));
    expect(await stub.pendingDescriptions(orgId)).toEqual([]);
    await stub.apply(orgId, metadata(3, [{ id: a, teams: [], description: "legal" }]));
    expect(await stub.pendingDescriptions(orgId)).toEqual([{ owner, text: "legal" }]);
    await stub.apply(orgId, metadata(4, [{ id: a, teams: [], description: "" }]));
    expect(await stub.pendingDescriptions(orgId)).toEqual([]);
  });

  it("doesn't save a vector for words that changed while it was being made", async () => {
    const { orgId, stub } = router();
    const a = crypto.randomUUID();
    await stub.apply(orgId, metadata(1, [{ id: a, teams: [], description: "old" }]));
    await stub.apply(orgId, metadata(2, [{ id: a, teams: [], description: "new" }]));
    await stub.saveDescriptions(orgId, [{ owner: `node:${a}`, text: "old", vector: [1] }]);
    expect(await stub.pendingDescriptions(orgId)).toEqual([{ owner: `node:${a}`, text: "new" }]);
  });

  it("hands out a few at a time", async () => {
    const { orgId, stub } = router();
    const nodes = Array.from({ length: MAX_PENDING_DESCRIPTIONS + 5 }, () => ({ id: crypto.randomUUID(), teams: [], description: "d" }));
    await stub.apply(orgId, metadata(1, nodes));
    expect(await stub.pendingDescriptions(orgId)).toHaveLength(MAX_PENDING_DESCRIPTIONS);
  });
});

describe("OrgDO's outbox", () => {
  async function org() {
    const orgId = crypto.randomUUID();
    const stub = env.ORG.getByName(`org:${orgId}`);
    await stub.create(orgId, { name: "Acme", ownerUserId: crypto.randomUUID() });
    return { orgId, stub, router: env.ROUTER.getByName(`router:${orgId}`) };
  }

  const write = (stub: DurableObjectStub<OrgDO>, statement: string, ...args: (string | number)[]) =>
    runInDurableObject(stub, (_i: OrgDO, s) => { s.storage.sql.exec(statement, ...args); });

  const dirty = (stub: DurableObjectStub<OrgDO>) =>
    runInDurableObject(stub, (_i: OrgDO, s) => s.storage.sql.exec<{ n: number }>("SELECT count(*) AS n FROM routing_dirty").one().n);

  it("marks every write the router copies, whichever path made it", async () => {
    const { stub } = await org();
    const node = crypto.randomUUID();
    await write(stub, "DELETE FROM routing_dirty");
    await write(stub, "INSERT INTO nodes (id, name, owner_user_id, created_at) VALUES (?, 'laptop', ?, 0)", node, crypto.randomUUID());
    expect(await dirty(stub)).toBe(1);
    await write(stub, "DELETE FROM routing_dirty");
    await write(stub, "UPDATE nodes SET description = 'finance' WHERE id = ?", node);
    expect(await dirty(stub)).toBe(1);
    await write(stub, "DELETE FROM routing_dirty");
    await write(stub, "INSERT INTO teams (id, name, path, created_at) VALUES ('t', 'T', 't', 0)");
    expect(await dirty(stub)).toBe(1);
    await write(stub, "DELETE FROM routing_dirty");
    await write(stub, "INSERT INTO team_nodes (team_id, node_id) VALUES ('t', ?)", node);
    expect(await dirty(stub)).toBe(1);
    await write(stub, "DELETE FROM routing_dirty");
    await write(stub, "UPDATE teams SET description = 'sales' WHERE id = 't'");
    expect(await dirty(stub)).toBe(1);
    await write(stub, "DELETE FROM routing_dirty");
    await write(stub, "UPDATE nodes SET status = 'inactive' WHERE id = ?", node);
    expect(await dirty(stub)).toBe(1);
  });

  it("delivers a fresh snapshot to the router on the alarm", async () => {
    const { orgId, stub, router: r } = await org();
    const node = crypto.randomUUID();
    await write(stub, "INSERT INTO nodes (id, name, owner_user_id, description, status, created_at) VALUES (?, 'laptop', ?, 'finance', 'active', 0)", node, crypto.randomUUID());
    await write(stub, "INSERT INTO teams (id, name, path, description, created_at) VALUES ('t', 'T', 't', 'sales', 0)");
    await write(stub, "INSERT INTO team_nodes (team_id, node_id) VALUES ('t', ?)", node);
    await stub.forget(orgId, crypto.randomUUID()); // any path that schedules
    await runDurableObjectAlarm(stub);
    await until(async () => (await r.node(orgId, node)) !== null);
    expect((await r.node(orgId, node))?.teams).toEqual(["t"]);
    expect((await r.pendingDescriptions(orgId)).map((d) => d.text).sort()).toEqual(["finance", "sales"]);
    expect(await dirty(stub)).toBe(0);
  });

  it("leaves an inactive node out of the snapshot, so a removed node goes from the router", async () => {
    const { orgId, stub, router: r } = await org();
    const node = crypto.randomUUID();
    await write(stub, "INSERT INTO nodes (id, name, owner_user_id, status, created_at) VALUES (?, 'laptop', ?, 'active', 0)", node, crypto.randomUUID());
    await stub.forget(orgId, crypto.randomUUID());
    await runDurableObjectAlarm(stub);
    await until(async () => (await r.node(orgId, node)) !== null);
    await write(stub, "UPDATE nodes SET status = 'inactive', device_public_key = NULL WHERE id = ?", node);
    await stub.forget(orgId, crypto.randomUUID());
    await runDurableObjectAlarm(stub);
    await until(async () => (await r.node(orgId, node)) === null);
  });
});

describe("a node's frames", () => {
  async function connected() {
    const orgId = crypto.randomUUID();
    await env.ORG.getByName(`org:${orgId}`).create(orgId, { name: "Acme", ownerUserId: crypto.randomUUID() });
    const node = await FakeNode.create(orgId);
    await runInDurableObject(env.ORG.getByName(`org:${orgId}`), (_i: OrgDO, s) => {
      s.storage.sql.exec(
        "INSERT INTO nodes (id, name, owner_user_id, scope, floor, status, device_public_key, created_at) VALUES (?, 'laptop', (SELECT owner_user_id FROM identity), 'company', 'C', 'active', ?, 0)",
        node.id, node.publicKey,
      );
    });
    const end = opened(await node.connect(await node.token()));
    await until(() => end.received.length === 3);
    return { orgId, node, end, r: env.ROUTER.getByName(`router:${orgId}`), stub: env.NODE.getByName(`node:${orgId}:${node.id}`) };
  }

  it("reach the router through NodeDO's outbox, in order", async () => {
    const { orgId, node, end, r } = await connected();
    const stats = { type: "node_stats", v: 2, bands: [{ lo: "A", hi: "B", files: { ".pdf": 3 } }] };
    end.ws.send(JSON.stringify(stats));
    end.ws.send(JSON.stringify(PROFILE));
    end.ws.send(JSON.stringify({ ...PROFILE, model: "n" }));
    await until(async () => (await r.node(orgId, node.id))?.profile?.model === "n");
    expect((await r.node(orgId, node.id))?.stats).toEqual(stats);
  });

  it("are dropped from NodeDO when the node is revoked", async () => {
    const { orgId, node, end, r, stub } = await connected();
    end.ws.send(JSON.stringify(PROFILE));
    await until(async () => (await r.node(orgId, node.id))?.profile?.model === "m");
    await stub.apply(orgId, node.id, { source: `org:${orgId}`, seq: 1, kind: "revoke", payload: {} });
    await runInDurableObject(stub, (_i, s) => {
      expect(s.storage.sql.exec("SELECT count(*) AS n FROM profile").one()).toEqual({ n: 0 });
      expect(s.storage.sql.exec("SELECT count(*) AS n FROM stats").one()).toEqual({ n: 0 });
    });
  });

  it("ignores a profile that carries anything else, and the node stays connected", async () => {
    const { orgId, node, end, r, stub } = await connected();
    end.ws.send(JSON.stringify({ ...PROFILE, bands: [{ lo: "A", hi: "B", centroids: ["AAAAAA"], terms: ["acme"] }] }));
    end.ws.send(JSON.stringify({ type: "ping" }));
    await until(() => end.received.length === 4);
    // The connect made the org's routing key, so OrgDO's snapshot may have put the node in the router: with no profile.
    expect((await r.node(orgId, node.id))?.profile ?? null).toBeNull();
    expect(end.closed).toBeNull();
    await runInDurableObject(stub, (_i, s) => {
      expect(s.storage.sql.exec("SELECT count(*) AS n FROM profile").one()).toEqual({ n: 0 });
    });
  });
});

describe("a purge", () => {
  it("empties the copy, and its identity with it", async () => {
    const { orgId, stub } = router();
    const a = crypto.randomUUID();
    await stub.apply(orgId, metadata(1, [{ id: a, teams: [], description: "d" }]));
    await stub.purge(orgId);
    await runInDurableObject(stub, (_i: RouterDO, s) => {
      for (const table of ["nodes", "descriptions", "inbox", "identity"]) {
        expect(s.storage.sql.exec(`SELECT count(*) AS n FROM ${table}`).one(), table).toEqual({ n: 0 });
      }
    });
  });
});

describe("a route", () => {
  /** int8 unit vectors along one axis, as the aligner sends them. */
  const along = (axis: number) => btoa(String.fromCharCode(...[0, 1, 2, 3].map((i) => (i === axis ? 127 : 0)))).replace(/=+$/, "");
  const profile = (axis: number, hi = "A", model = "m") => ({ type: "node_profile", v: 2, model, dimension: 4, bands: [{ lo: "A", hi, centroids: [along(axis)] }] });
  const X = [1, 0, 0, 0];

  async function org(mode: string, axes: number[], hi = "A", model = "m") {
    const { orgId, stub } = router();
    const ids = axes.map(() => crypto.randomUUID());
    await stub.apply(orgId, metadata(1, ids.map((id) => ({ id, teams: [], description: "" })), [], mode));
    for (const [i, id] of ids.entries()) {
      await stub.apply(orgId, { source: `node:${orgId}:${id}`, seq: 1, kind: "node_profile", payload: { nodeId: id, frame: profile(axes[i] ?? 0, hi, model) } });
    }
    const ask = (question: number[] | null, level = "C") => ({ model: "m", question, nodes: ids.map((nodeId) => ({ nodeId, level })), teams: ["t"], mentionsSource: false, fileTypes: [] });
    return { orgId, stub, ids, ask };
  }

  /** 40 nodes about axis 1, and the first about axis 0: more than the budget, so a route narrows. */
  const FLEET = [0, ...Array.from({ length: 39 }, () => 1)];

  /** 100 nodes: wide routing (half, 50) is bigger than the settled one (30), which FLEET of 40 does not show. */
  const BIG = [0, ...Array.from({ length: 99 }, () => 1)];

  it("asks everyone and learns nothing while off", async () => {
    const { orgId, stub, ids, ask } = await org("off", FLEET);
    expect(await stub.route(orgId, "q", ask(X))).toEqual({ nodeIds: ids, chosen: ids, measured: false, cluster: null });
  });

  it("in shadow asks everyone and picks the node its profile says", async () => {
    const { orgId, stub, ids, ask } = await org("shadow", FLEET);
    const answer = await stub.route(orgId, "q", ask(X));
    expect(answer.nodeIds).toEqual(ids);
    expect(answer.measured).toBe(true);
    expect(answer.chosen).toContain(ids[0]);
    expect(answer.chosen.length).toBeLessThan(ids.length);
  });

  it("ignores a profile in another model", async () => {
    const { orgId, stub, ask } = await org("shadow", FLEET, "A", "another-model");
    expect((await stub.route(orgId, "q", ask(X))).chosen).toHaveLength(FLEET.length); // all cold: no narrowing
  });

  it("doesn't let a band above the asker's level decide", async () => {
    const { orgId, stub, ask } = await org("shadow", FLEET, "ZZ");
    expect((await stub.route(orgId, "q", ask(X, "C"))).chosen).toHaveLength(FLEET.length); // nothing readable: cold
  });

  it("asks everyone when the prompt names a file", async () => {
    const { orgId, stub, ids, ask } = await org("shadow", FLEET);
    expect((await stub.route(orgId, "what's in q3.pdf?", ask(X))).chosen).toHaveLength(ids.length);
  });

  /**
   * `cited` measured questions whose answers cited a computer, in the first `kept` of which the
   * route held it (hits first, so a gate judging as it goes sees the misses last).
   */
  const measure = async (stub: ReturnType<typeof router>["stub"], orgId: string, cited: number, kept: number) => {
    for (let i = 0; i < cited; i++) {
      await stub.outcome(orgId, {
        cluster: null, teams: [], queried: ["a", "b"], chosen: i < kept ? ["a"] : ["b"], measured: true,
        cited: { a: 1 }, onTime: [], late: [],
      });
    }
    return stub.status(orgId);
  };

  it("is live on the first question when the setting is on, and narrows the route", async () => {
    const { orgId, stub, ids, ask } = await org("on", FLEET);
    expect(await stub.status(orgId)).toMatchObject({ mode: "on", live: true, sessions: 0 });
    vi.spyOn(Math, "random").mockReturnValue(0.99); // not an audited question
    try {
      const routed = await stub.route(orgId, "q", ask(X));
      expect(routed.nodeIds.length).toBeLessThan(ids.length);
      expect(routed.nodeIds).toEqual(routed.chosen);
      expect(routed.chosen).toContain(ids[0]);
      expect(routed.measured).toBe(false);
    } finally {
      vi.restoreAllMocks();
    }
  });

  it("audits often while unproven and less as audited answers confirm it", async () => {
    const { orgId, stub, ids, ask } = await org("on", FLEET);
    expect(await stub.status(orgId)).toMatchObject({ warmth: 0, auditShare: 0.2 });
    const random = vi.spyOn(Math, "random");
    try {
      random.mockReturnValue(0.15); // inside the audit share of 0.2
      const first = await stub.route(orgId, "q", ask(X));
      expect(first.nodeIds).toEqual(ids);
      expect(first.measured).toBe(true);

      await measure(stub, orgId, 300, 300); // 300 questions, all kept: proven
      expect(await stub.status(orgId)).toMatchObject({ live: true, warmth: 1, auditShare: 0.05 });
      const later = await stub.route(orgId, "q", ask(X));
      expect(later.nodeIds.length).toBeLessThan(ids.length);
      expect(later.measured).toBe(false);
      random.mockReturnValue(0.01); // still inside the floor of 0.05
      expect(await stub.route(orgId, "q", ask(X))).toMatchObject({ nodeIds: ids, measured: true });
    } finally {
      vi.restoreAllMocks();
    }
  });

  it("doesn't turn off on a sample too small to judge", async () => {
    const { orgId, stub } = await org("on", FLEET);
    expect(await measure(stub, orgId, 20, 0)).toMatchObject({ live: true, cited: 20, kept: 0 });
  });

  it("turns itself off below 0.95 once enough was cited", async () => {
    const { orgId, stub } = await org("on", FLEET);
    expect(await measure(stub, orgId, 100, 90)).toMatchObject({ live: false, cited: 100, kept: 90 });
  });

  it("comes back only when the Wilson bound on its recall reaches 0.95", async () => {
    const { orgId, stub } = await org("on", FLEET);
    expect(await measure(stub, orgId, 100, 90)).toMatchObject({ live: false });
    // 190 of 200 is 0.95 flat, but a sample that size can't vouch for it.
    expect(wilsonLower(190, 200)).toBeLessThan(0.95);
    expect(await measure(stub, orgId, 100, 100)).toMatchObject({ live: false, cited: 200, kept: 190 });
    // 290 of 300 is 0.967 observed, and the bound is still 0.94.
    expect(wilsonLower(290, 300)).toBeLessThan(0.95);
    expect(await measure(stub, orgId, 100, 100)).toMatchObject({ live: false, cited: 300, kept: 290 });
    // 390 of 400: the bound reaches 0.95 and routing comes back.
    expect(wilsonLower(390, 400)).toBeGreaterThanOrEqual(0.95);
    expect(await measure(stub, orgId, 100, 100)).toMatchObject({ live: true, cited: 400, kept: 390 });
  });

  it("stays off at 0.96 observed recall: a sample of 250 can't vouch for it", async () => {
    const { orgId, stub } = await org("on", FLEET);
    await measure(stub, orgId, 100, 90);
    expect(wilsonLower(240, 250)).toBeLessThan(0.95);
    expect(await measure(stub, orgId, 150, 150)).toMatchObject({ live: false, cited: 250, kept: 240 });
  });

  it("goes live when the setting is set to on, unless what was measured says not to", async () => {
    const good = await org("shadow", FLEET);
    expect((await good.stub.status(good.orgId)).live).toBe(false);
    await good.stub.apply(good.orgId, metadata(2, good.ids.map((id) => ({ id, teams: [], description: "" })), [], "on"));
    expect(await good.stub.status(good.orgId)).toMatchObject({ mode: "on", live: true });

    const bad = await org("shadow", FLEET);
    expect(await measure(bad.stub, bad.orgId, 100, 90)).toMatchObject({ live: false });
    await bad.stub.apply(bad.orgId, metadata(2, bad.ids.map((id) => ({ id, teams: [], description: "" })), [], "on"));
    expect(await bad.stub.status(bad.orgId)).toMatchObject({ mode: "on", live: false });

    // Off again and on again with nothing against it: live again.
    await good.stub.apply(good.orgId, metadata(3, [], [], "off"));
    await good.stub.apply(good.orgId, metadata(4, [], [], "on"));
    expect((await good.stub.status(good.orgId)).live).toBe(true);
  });

  it("the migration clears what was measured under the old meaning, and makes an org set to on live", async () => {
    const { orgId, stub } = await org("on", FLEET);
    await measure(stub, orgId, 40, 10); // off by now, on the old meaning
    await runInDurableObject(stub, (_i: RouterDO, s) => {
      s.storage.sql.exec("UPDATE state SET mode = 'on', live = 0");
      s.storage.sql.exec("UPDATE schema_version SET version = ?", STEPS.length - 3);
      migrate(s.storage.sql, STEPS.slice(0, -2));
      expect(s.storage.sql.exec("SELECT mode, live FROM state").one()).toEqual({ mode: "on", live: 1 });
      expect(s.storage.sql.exec("SELECT count(*) AS n FROM measured").one()).toEqual({ n: 0 });
      s.storage.sql.exec("INSERT INTO measured (cited, kept) VALUES (1, 0)");
      s.storage.sql.exec("UPDATE state SET mode = 'shadow', live = 0");
      s.storage.sql.exec("UPDATE schema_version SET version = ?", STEPS.length - 3);
      migrate(s.storage.sql, STEPS.slice(0, -2));
      expect(s.storage.sql.exec("SELECT mode, live FROM state").one()).toEqual({ mode: "shadow", live: 0 });
      expect(s.storage.sql.exec("SELECT count(*) AS n FROM measured").one()).toEqual({ n: 0 });
    });
  });

  it("stays in shadow however good the numbers, if the setting is shadow", async () => {
    const { orgId, stub } = await org("shadow", [0]);
    expect(await measure(stub, orgId, GATE_WINDOW, GATE_WINDOW)).toMatchObject({ live: false, sessions: GATE_WINDOW });
  });

  it("still measures when live: some questions go to every node", async () => {
    const { orgId, stub, ids, ask } = await org("on", FLEET);
    await measure(stub, orgId, GATE_WINDOW, GATE_WINDOW);
    const random = vi.spyOn(Math, "random");
    random.mockReturnValue(0.01); // an audited question; route's own draws are fine with this
    const audited = await stub.route(orgId, "q", ask(X));
    expect(audited.nodeIds).toEqual(ids);
    expect(audited.measured).toBe(true);
    vi.restoreAllMocks();
  });

  it("measures questions, not documents or nodes, and learns nothing from an answer that cites nothing", async () => {
    const { orgId, stub } = await org("shadow", [0]);
    const end = (cited: Record<string, number>) => stub.outcome(orgId, {
      cluster: 1, teams: [], queried: ["a", "b"], chosen: ["a"], measured: true, cited, onTime: [], late: [],
    });
    await end({ a: 5, b: 1 });
    await end({});
    expect(await stub.status(orgId)).toMatchObject({ sessions: 2, cited: 1, kept: 1 });
    await runInDurableObject(stub, (_i: RouterDO, s) => {
      expect(s.storage.sql.exec("SELECT count(*) AS n, sum(cited) AS hits, sum(missed) AS misses FROM evidence").one()).toEqual({ n: 2, hits: 2, misses: 0 });
    });
  });

  it("does not count a route that held every computer asked: it cannot miss, so it proves nothing", async () => {
    const { orgId, stub } = await org("shadow", [0]);
    const end = (chosen: string[], cited: Record<string, number>) => stub.outcome(orgId, {
      cluster: null, teams: [], queried: ["a", "b"], chosen, measured: true, cited, onTime: [], late: [],
    });
    await end(["a", "b"], { a: 1 }); // everyone held: no row
    await end(["b", "a"], { b: 1 });
    expect(await stub.status(orgId)).toMatchObject({ sessions: 0, cited: 0, kept: 0 });
    await end(["a"], { a: 1 }); // a narrowed route does count
    expect(await stub.status(orgId)).toMatchObject({ sessions: 1, cited: 1, kept: 1 });
  });

  it("returns its own ranking, best first, as node ids and scores only", async () => {
    const { orgId, stub, ids, ask } = await org("shadow", FLEET);
    const answer = await stub.route(orgId, "q", ask(X));
    expect(answer.ranking).toHaveLength(ids.length);
    expect([...(answer.ranking ?? []).map(([id]) => id)].sort()).toEqual([...ids].sort());
    const scores = (answer.ranking ?? []).map(([, s]) => s ?? 0);
    expect(scores).toEqual([...scores].sort((x, y) => Number(y) - Number(x)));
  });

  it("counts a question as kept when the route held any of the computers it cited", async () => {
    const { orgId, stub } = await org("shadow", [0]);
    const end = (chosen: string[], cited: Record<string, number>) => stub.outcome(orgId, {
      cluster: null, teams: [], queried: ["a", "b"], chosen, measured: true, cited, onTime: [], late: [],
    });
    await end(["a"], { a: 3, b: 1 }); // cited two, the route held one
    expect(await stub.status(orgId)).toMatchObject({ sessions: 1, cited: 1, kept: 1 });
    await end(["a"], { b: 2 }); // cited only a computer the route left out
    expect(await stub.status(orgId)).toMatchObject({ sessions: 2, cited: 2, kept: 1 });
    await end(["a"], {}); // cited nothing: a session, but nothing to judge
    expect(await stub.status(orgId)).toMatchObject({ sessions: 3, cited: 2, kept: 1 });
  });

  it("records the settled route while not live, however unproven live routing would be", async () => {
    const wideRoute = async () => {
      // Live and unproven (warmth 0): the route as served is wide.
      const { orgId, stub, ask } = await org("on", BIG);
      vi.spyOn(Math, "random").mockReturnValue(0.99); // not audited
      try {
        return (await stub.route(orgId, "q", ask(X))).chosen;
      } finally {
        vi.restoreAllMocks();
      }
    };
    const wide = await wideRoute();
    const shadow = await org("shadow", BIG);
    const off = await org("on", BIG);
    await runInDurableObject(off.stub, (_i: RouterDO, s) => {
      s.storage.sql.exec("UPDATE state SET live = 0");
    });
    for (const { orgId, stub, ids, ask } of [shadow, off]) {
      expect(await stub.status(orgId)).toMatchObject({ warmth: 0, live: false });
      const answer = await stub.route(orgId, "q", ask(X));
      expect(answer).toMatchObject({ nodeIds: ids, measured: true });
      expect(answer.chosen).toContain(ids[0]);
      expect(answer.chosen.length).toBeLessThan(wide.length);
    }
  });

  it("switches itself off, then back on once the settled route has proven itself", async () => {
    const { orgId, stub, ids, ask } = await org("on", BIG);
    expect(await measure(stub, orgId, 30, 0)).toMatchObject({ live: false, cited: 30, kept: 0, warmth: 0 });
    // Off: everyone is asked, and what is recorded is the settled route even though warmth is 0.
    const answer = await stub.route(orgId, "q", ask(X));
    expect(answer).toMatchObject({ nodeIds: ids, measured: true });
    expect(answer.chosen.length).toBeLessThan(ids.length / 2);
    // The 30 old misses stay in the window: 819 hits are the fewest that lift the Wilson bound to 0.95.
    expect(wilsonLower(818, 848)).toBeLessThan(0.95);
    expect(wilsonLower(819, 849)).toBeGreaterThanOrEqual(0.95);
    expect(await measure(stub, orgId, 818, 818)).toMatchObject({ live: false, cited: 848, kept: 818 });
    expect(await measure(stub, orgId, 1, 1)).toMatchObject({ live: true, cited: 849, kept: 819 });
  });

  it("learns which nodes a cluster's answers cite", async () => {
    const { orgId, stub, ids, ask } = await org("shadow", FLEET);
    const { cluster } = await stub.route(orgId, "q", ask(X));
    const [a, b] = ids;
    await stub.outcome(orgId, {
      cluster, teams: ["t"], queried: [a ?? "", b ?? ""], chosen: [a ?? ""], measured: true, cited: { [a ?? ""]: 2 }, onTime: [a ?? ""], late: [b ?? ""],
    });
    await runInDurableObject(stub, (_i: RouterDO, s) => {
      const rows = s.storage.sql.exec("SELECT node_id, cited, missed FROM evidence ORDER BY cited DESC").toArray();
      expect(rows).toEqual([{ node_id: a, cited: 1, missed: 0 }, { node_id: b, cited: 0, missed: 1 }]);
      expect(s.storage.sql.exec("SELECT on_time, late FROM timing WHERE node_id = ?", b ?? "").one()).toEqual({ on_time: 0, late: 1 });
    });
  });

  describe("no_match", () => {
    const rows = (s: { storage: { sql: SqlStorage } }) => s.storage.sql.exec("SELECT node_id, cited, missed, no_match FROM evidence ORDER BY node_id").toArray();

    it("adds the column on an existing database", async () => {
      const { stub } = await org("shadow", [0]);
      await runInDurableObject(stub, (_i: RouterDO, s) => {
        s.storage.sql.exec("ALTER TABLE evidence DROP COLUMN no_match");
        s.storage.sql.exec("INSERT INTO evidence (node_id, cluster, team, cited, missed) VALUES ('x', 1, '', 2, 3)");
        s.storage.sql.exec("UPDATE schema_version SET version = ?", STEPS.length - 2);
        migrate(s.storage.sql, STEPS.slice(0, -1));
        expect(rows(s)).toEqual([{ node_id: "x", cited: 2, missed: 3, no_match: 0 }]);
      });
    });

    it("counts a no_match node as a miss, and apart, when the answer cited another node", async () => {
      const { orgId, stub } = await org("shadow", [0]);
      await stub.outcome(orgId, {
        cluster: 1, teams: [], queried: ["a", "b", "c"], chosen: ["a"], measured: false, cited: { a: 2 }, noMatch: ["b"], onTime: [], late: [],
      });
      await runInDurableObject(stub, (_i: RouterDO, s) => {
        expect(rows(s)).toEqual([
          { node_id: "a", cited: 1, missed: 0, no_match: 0 },
          { node_id: "b", cited: 0, missed: 1, no_match: 1 },
          { node_id: "c", cited: 0, missed: 1, no_match: 0 },
        ]);
      });
    });

    it("touches only the no_match nodes when the answer cited nothing", async () => {
      const { orgId, stub } = await org("shadow", [0]);
      await stub.outcome(orgId, {
        cluster: 1, teams: [], queried: ["a", "b", "c"], chosen: ["a"], measured: false, cited: {}, noMatch: ["b", "gone"], onTime: [], late: [],
      });
      await runInDurableObject(stub, (_i: RouterDO, s) => {
        expect(rows(s)).toEqual([{ node_id: "b", cited: 0, missed: 1, no_match: 1 }]);
      });
    });

    it("behaves as before for an outcome without noMatch", async () => {
      const { orgId, stub } = await org("shadow", [0]);
      await stub.outcome(orgId, { cluster: 1, teams: [], queried: ["a", "b"], chosen: ["a"], measured: false, cited: { a: 1 }, onTime: [], late: [] });
      await stub.outcome(orgId, { cluster: 1, teams: [], queried: ["a", "b"], chosen: ["a"], measured: false, cited: {}, onTime: [], late: [] });
      await runInDurableObject(stub, (_i: RouterDO, s) => {
        expect(rows(s)).toEqual([{ node_id: "a", cited: 1, missed: 0, no_match: 0 }, { node_id: "b", cited: 0, missed: 1, no_match: 0 }]);
      });
    });
  });
});

describe("the admin's side", () => {
  async function workspace() {
    const orgId = crypto.randomUUID();
    const [admin, member, owner] = [crypto.randomUUID(), crypto.randomUUID(), crypto.randomUUID()];
    for (const user of [admin, member]) await account(user);
    const org = env.ORG.getByName(`org:${orgId}`);
    await org.create(orgId, { name: "Acme", ownerUserId: owner });
    const node = crypto.randomUUID();
    await runInDurableObject(org, (_i: OrgDO, s) => {
      s.storage.sql.exec("INSERT INTO members (user_id, role, clearance, created_at) VALUES (?, 'admin', 'ZZ', 0), (?, 'user', 'C', 0)", admin, member);
      s.storage.sql.exec("INSERT INTO nodes (id, name, owner_user_id, scope, floor, status, created_at) VALUES (?, 'laptop', ?, 'company', 'A', 'active', 0)", node, owner);
    });
    const call = async (who: string, method: string, path: string, body?: unknown) => {
      const r = await exports.default.fetch(`https://control.internal${path}`, {
        method, headers: { "X-Swarm-User": who, "X-Swarm-Org": orgId, "X-Swarm-Email": "x@x.test", "X-Swarm-Epoch": "0", "Content-Type": "application/json" },
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      });
      return { status: r.status, json: await r.json<Record<string, unknown>>() };
    };
    return { orgId, org, node, admin, member, call };
  }

  it("lets a workspace admin set the routing, and tells the router", async () => {
    const { orgId, org, admin, member, call } = await workspace();
    expect((await call(member, "GET", "/relay/routing")).status).toBe(403);
    expect((await call(member, "PUT", "/relay/routing", { mode: "on" })).status).toBe(403);
    expect((await call(admin, "PUT", "/relay/routing", { mode: "sideways" })).status).toBe(422);
    expect((await call(admin, "GET", "/relay/routing")).json).toEqual({ mode: "off", live: false, profiled: 0, sessions: 0, recall: null, warmth: 0, auditShare: 0.2 });
    expect((await call(admin, "PUT", "/relay/routing", { mode: "shadow" })).status).toBe(200);
    await runDurableObjectAlarm(org);
    await until(async () => (await env.ROUTER.getByName(`router:${orgId}`).mode(orgId)) === "shadow");
    expect((await call(admin, "GET", "/relay/routing")).json).toMatchObject({ mode: "shadow" });
  });

  it("lets a node's admin describe it, optionally, and hands the words to the router", async () => {
    const { orgId, org, admin, member, call } = await workspace();
    expect((await call(member, "PUT", "/relay/nodes/laptop/description", { description: "x" })).status).toBe(403);
    expect((await call(admin, "PUT", "/relay/nodes/laptop/description", { description: "y".repeat(501) })).status).toBe(422);
    expect((await call(admin, "PUT", "/relay/nodes/laptop/description", { description: " Finance reports " })).json)
      .toEqual({ node_name: "laptop", description: "Finance reports" });
    await runDurableObjectAlarm(org);
    await until(async () => (await env.ROUTER.getByName(`router:${orgId}`).pendingDescriptions(orgId)).length === 1);
    expect(((await call(admin, "GET", "/relay/nodes")).json as unknown as { description: string }[])[0]?.description).toBe("Finance reports");
  });

  it("counts only what the caller may read on the node", async () => {
    const { node, orgId, admin, member, call } = await workspace();
    await runInDurableObject(env.NODE.getByName(`node:${orgId}:${node}`), (_i, s) => {
      s.storage.sql.exec("INSERT OR REPLACE INTO identity (one, org_id, node_id) VALUES (1, ?, ?)", orgId, node);
      s.storage.sql.exec("INSERT INTO stats (one, frame, at) VALUES (1, ?, 0)", JSON.stringify({
        type: "node_stats", v: 2, bands: [{ lo: "A", hi: "B", files: { ".pdf": 2 } }, { lo: "M", hi: "ZZ", files: { ".pdf": 5, ".csv": 9 } }],
      }));
    });
    expect((await call(member, "GET", "/relay/nodes/laptop/summary")).json).toEqual({ node_name: "laptop", description: "", files: { ".pdf": 2 } });
    expect((await call(admin, "GET", "/relay/nodes/laptop/summary")).json).toMatchObject({ files: { ".pdf": 7, ".csv": 9 } });
  });
});
