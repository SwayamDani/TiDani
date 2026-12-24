// The outbox (P4.4): at least once, in order per target, backoff, the dead-letter table; and
// the receiving end, once per (source, seq). Run in an OrgDO's own SQLite.

import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { describe, expect, it } from "vitest";
import type { OrgDO } from "../src/org.ts";
import { backoffMs, DRAIN_BATCH, type Effect, firstDelivery, MAX_ATTEMPTS, Outbox } from "../src/outbox.ts";
import { opened, registeredNode, until } from "./helpers.ts";

async function newOrg() {
  const orgId = crypto.randomUUID();
  const org = env.ORG.getByName(`org:${orgId}`);
  await org.create(orgId, { name: "outbox", ownerUserId: crypto.randomUUID() });
  return { orgId, org };
}

/** Run `body` against a fresh org's SQLite with an Outbox on it. */
async function inOrg<T>(body: (outbox: Outbox, sql: SqlStorage) => T | Promise<T>): Promise<T> {
  const { orgId, org } = await newOrg();
  return runInDurableObject(org, (_i: OrgDO, state) => body(new Outbox(state.storage.sql, `org:${orgId}`), state.storage.sql));
}

describe("the outbox", () => {
  it("delivers in seq order and forgets what was delivered", async () => {
    const got = await inOrg(async (outbox) => {
      const seen: string[] = [];
      outbox.enqueue("a", "k", { n: 1 }, 0);
      outbox.enqueue("b", "k", { n: 2 }, 0);
      outbox.enqueue("a", "k", { n: 3 }, 0);
      const counts = await outbox.drain((target, e) => { seen.push(`${target}${String(e.payload["n"])}`); }, 0);
      return { seen, counts, after: outbox.stats(0) };
    });
    expect(got.seen).toEqual(["a1", "b2", "a3"]);
    expect(got.counts).toEqual({ delivered: 3, retried: 0, dead: 0 });
    expect(got.after).toEqual({ pending: 0, oldestMs: null, dead: 0 });
  });

  it("holds a failing target's later effects back, and lets other targets through", async () => {
    const got = await inOrg(async (outbox, sql) => {
      outbox.enqueue("down", "k", { n: 1 }, 0);
      outbox.enqueue("up", "k", { n: 2 }, 0);
      outbox.enqueue("down", "k", { n: 3 }, 0);
      const seen: number[] = [];
      const deliver = (target: string, e: Effect) => {
        if (target === "down") throw new TypeError("unreachable");
        seen.push(e.payload["n"] as number);
      };
      const first = await outbox.drain(deliver, 0);
      const waiting = sql.exec<{ seq: number; attempts: number; next_at: number }>("SELECT seq, attempts, next_at FROM outbox ORDER BY seq").toArray();
      // Not due yet: nothing is tried.
      const early = await outbox.drain(deliver, 1);
      return { first, seen, waiting, early };
    });
    expect(got.first).toEqual({ delivered: 1, retried: 1, dead: 0 });
    expect(got.seen).toEqual([2]);
    expect(got.waiting.map((w) => w.attempts)).toEqual([1, 0]);
    expect(got.waiting[0]?.next_at).toBeGreaterThanOrEqual(500);
    expect(got.early).toEqual({ delivered: 0, retried: 0, dead: 0 });
  });

  it("gives up after MAX_ATTEMPTS into outbox_dead, and the target's next effect goes on", async () => {
    const got = await inOrg(async (outbox, sql) => {
      outbox.enqueue("t", "doomed", {}, 0);
      outbox.enqueue("t", "fine", {}, 0);
      const seen: string[] = [];
      const deliver = (_t: string, e: Effect) => {
        if (e.kind === "doomed") throw new RangeError("refused");
        seen.push(e.kind);
      };
      // Each drain past the longest backoff, so every one retries.
      const hour = 3600 * 1000;
      for (let i = 0; i <= MAX_ATTEMPTS; i++) await outbox.drain(deliver, i * hour);
      return { seen, dead: sql.exec<{ kind: string; attempts: number; error: string }>("SELECT kind, attempts, error FROM outbox_dead").toArray(), stats: outbox.stats() };
    });
    expect(got.dead).toEqual([{ kind: "doomed", attempts: MAX_ATTEMPTS, error: "RangeError" }]);
    expect(got.seen).toEqual(["fine"]);
    expect(got.stats).toMatchObject({ pending: 0, dead: 1 });
  });

  it("takes at most DRAIN_BATCH per drain", async () => {
    const got = await inOrg(async (outbox) => {
      for (let i = 0; i < DRAIN_BATCH + 5; i++) outbox.enqueue(`t${String(i)}`, "k", {}, 0);
      const first = await outbox.drain(() => undefined, 0);
      return { first, left: outbox.stats(0).pending };
    });
    expect(got.first.delivered).toBe(DRAIN_BATCH);
    expect(got.left).toBe(5);
  });

  it("never reuses a seq, even once it has drained empty", async () => {
    const seqs = await inOrg(async (outbox) => {
      const a = outbox.enqueue("t", "k", {}, 0);
      await outbox.drain(() => undefined, 0);
      return [a, outbox.enqueue("t", "k", {}, 0)];
    });
    expect(seqs[1]).toBeGreaterThan(seqs[0] ?? Infinity);
  });

  it("backs off from 1 s, doubling, to at most 15 minutes, always at least half the ceiling", () => {
    expect(backoffMs(0, () => 0)).toBe(500);
    expect(backoffMs(0, () => 1)).toBe(1000);
    expect(backoffMs(3, () => 0)).toBe(4000);
    expect(backoffMs(40, () => 1)).toBe(15 * 60 * 1000);
  });
});

describe("the receiving end", () => {
  it("applies an effect once per (source, seq)", async () => {
    const got = await inOrg((_o, sql) => {
      sql.exec("CREATE TABLE inbox (source TEXT PRIMARY KEY, seq INTEGER NOT NULL)");
      return [
        firstDelivery(sql, { source: "org:a", seq: 1 }),
        firstDelivery(sql, { source: "org:a", seq: 1 }),
        firstDelivery(sql, { source: "org:b", seq: 1 }),
        firstDelivery(sql, { source: "org:a", seq: 2 }),
        firstDelivery(sql, { source: "org:a", seq: 1 }),
      ];
    });
    expect(got).toEqual([true, false, true, true, false]);
  });
});

describe("NodeDO, receiving its org's effects", () => {
  async function connectedNode(orgId: string) {
    const node = await registeredNode(orgId);
    const end = opened(await node.connect(await node.token()));
    await until(() => end.received.length === 3);
    return { node, end, stub: env.NODE.getByName(`node:${orgId}:${node.id}`) };
  }

  it("sends a node_config to the node, once, and ignores one from an older epoch", async () => {
    const orgId = crypto.randomUUID();
    const { node, end, stub } = await connectedNode(orgId);
    const effect = (seq: number, epoch: number, floor: string): Effect => ({
      source: `org:${orgId}`, seq, kind: "node_config", payload: { epoch, floor, issuer: "swarm-server" },
    });
    await stub.apply(orgId, node.id, effect(1, 5, "C"));
    await stub.apply(orgId, node.id, effect(1, 5, "C"));
    await stub.apply(orgId, node.id, effect(2, 4, "Z"));
    // The config OrgDO gave at connect, then the one applied (once; the older epoch's ignored).
    await until(() => end.received.filter((f) => f["type"] === "node_config").length === 2);
    expect(end.received.filter((f) => f["type"] === "node_config").at(-1)).toEqual(
      { type: "node_config", v: 2, node_id: node.id, org_id: orgId, floor: "C", issuer: "swarm-server" },
    );
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(end.received.filter((f) => f["type"] === "node_config")).toHaveLength(2);
  });

  it("closes the node's socket with 4003 on revoke", async () => {
    const orgId = crypto.randomUUID();
    const { node, end, stub } = await connectedNode(orgId);
    await stub.apply(orgId, node.id, { source: `org:${orgId}`, seq: 1, kind: "revoke", payload: {} });
    await until(() => end.closed !== null);
    expect(end.closed?.code).toBe(4003);
  });

  it("refuses another org's effects, and kinds it does not know", async () => {
    const orgId = crypto.randomUUID();
    const { node, stub } = await connectedNode(orgId);
    await expect(Promise.resolve(stub.apply(orgId, node.id, { source: `org:${crypto.randomUUID()}`, seq: 1, kind: "revoke", payload: {} })))
      .rejects.toThrow("not this node's org");
    await expect(Promise.resolve(stub.apply(orgId, node.id, { source: `org:${orgId}`, seq: 1, kind: "teleport", payload: {} })))
      .rejects.toThrow("unknown effect");
  });
});

describe("OrgDO's alarm", () => {
  it("delivers its effects to the org's NodeDOs and keeps an undeliverable one for the dead-letter table", async () => {
    const { orgId, org } = await newOrg();
    const node = await registeredNode(orgId);
    const end = opened(await node.connect(await node.token()));
    await until(() => end.received.length === 3);
    await runInDurableObject(org, (_i: OrgDO, state) => {
      // The node's registration has a router effect of its own to send: not what this is about.
      state.storage.sql.exec("DELETE FROM routing_dirty");
      const outbox = new Outbox(state.storage.sql, `org:${orgId}`);
      outbox.enqueue(`node:${orgId}:${node.id}`, "revoke", {});
      outbox.enqueue(`node:${crypto.randomUUID()}:${node.id}`, "revoke", {});
      return state.storage.setAlarm(Date.now());
    });
    await runDurableObjectAlarm(org);
    await until(() => end.closed !== null);
    expect(end.closed?.code).toBe(4003);
    expect(await org.outboxStats(orgId)).toMatchObject({ pending: 1, dead: 0 });
  });
});
