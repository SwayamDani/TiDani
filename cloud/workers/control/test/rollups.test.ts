// P5.5: the org's query events in hourly rollups, and the dashboards served from them.

import { runInDurableObject } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { describe, expect, it } from "vitest";
import type { OrgDO } from "../src/org.ts";
import { dailyCounts, HOUR_MS, sinceHour } from "../src/rollups.ts";
import { account } from "./helpers.ts";

async function org() {
  const orgId = crypto.randomUUID();
  const owner = crypto.randomUUID();
  const admin = crypto.randomUUID();
  const ann = crypto.randomUUID();
  const bob = crypto.randomUUID();
  const node = crypto.randomUUID();
  for (const user of [admin, ann, bob]) await account(user);
  const stub = env.ORG.getByName(`org:${orgId}`);
  await stub.create(orgId, { name: "metrics", ownerUserId: owner });
  await runInDurableObject(stub, (_i: OrgDO, s) => {
    const q = s.storage.sql;
    q.exec("INSERT INTO members (user_id, role, clearance, created_at) VALUES (?, 'admin', 'Z', 0), (?, 'user', 'A', 0), (?, 'user', 'A', 0)", admin, ann, bob);
    q.exec("INSERT INTO teams (id, name, path, created_at) VALUES ('t-eng', 'Engineering', 't-eng', 0), ('t-ops', 'Ops', 't-ops', 0), ('t-zz', 'Zebra', 't-zz', 0)");
    q.exec("INSERT INTO team_members (team_id, user_id, added_at) VALUES ('t-eng', ?, 0), ('t-eng', ?, 0), ('t-ops', ?, 0)", ann, bob, bob);
    q.exec("INSERT INTO nodes (id, name, owner_user_id, created_at) VALUES (?, 'laptop', ?, 0)", node, ann);
  });
  return { orgId, owner, admin, ann, bob, node, stub };
}

const event = (user: string, overrides: Record<string, unknown> = {}) => ({
  session_id: crypto.randomUUID(), user_id: user, ts: Date.now(), outcome: "ok", intent: "lookup", node_ids: [] as string[], duration_ms: 100, ...overrides,
});

async function get(o: Awaited<ReturnType<typeof org>>, path: string, user = o.admin, method = "GET") {
  const response = await exports.default.fetch(`https://control.internal${path}`, {
    method, headers: { "X-Swarm-Org": o.orgId, "X-Swarm-User": user, "X-Swarm-Email": "x@x.test", "X-Swarm-Epoch": "0" },
  });
  return { status: response.status, body: await response.json<Record<string, unknown>>() };
}

describe("rollups", () => {
  it("count each session once, however often the queue delivers it", async () => {
    const o = await org();
    const e = event(o.ann, { node_ids: [o.node, o.node] });
    expect(await o.stub.rollup(o.orgId, [e, event(o.bob)])).toEqual({ added: 2 });
    expect(await o.stub.rollup(o.orgId, [e])).toEqual({ added: 0 });
    const rows = await runInDurableObject(o.stub, (_i: OrgDO, s) => ({
      hours: s.storage.sql.exec("SELECT sum(n) AS n FROM query_hours").one(),
      nodes: s.storage.sql.exec("SELECT node_id, n FROM query_node_hours").toArray(),
    }));
    expect(rows.hours).toEqual({ n: 2 });
    expect(rows.nodes).toEqual([{ node_id: o.node, n: 1 }]);
  });

  it("start a range at the hour its cut falls in, and all time for a range the server doesn't know", () => {
    const now = Date.UTC(2026, 9, 24, 13, 30);
    expect(sinceHour("24h", now)).toBe(Date.UTC(2026, 9, 23, 13));
    expect(sinceHour("forever", now)).toBe(0);
    expect(sinceHour(null, now)).toBe(0);
  });
});

describe("the dashboards", () => {
  it("break the queries down by topic and node, and by team, within the range", async () => {
    const o = await org();
    await o.stub.rollup(o.orgId, [
      event(o.ann, { node_ids: [o.node] }), event(o.bob, { node_ids: [o.node, crypto.randomUUID()] }), event(o.bob, { intent: null }),
      event(o.ann, { ts: Date.now() - 40 * 24 * HOUR_MS, intent: "old" }),
    ]);
    const breakdown = await get(o, "/relay/metrics/breakdown");
    expect(breakdown.body).toEqual({
      topics: [{ topic: "lookup", count: 2 }, { topic: "general query", count: 1 }],
      per_node: [{ node: "laptop", queries: 2 }, { node: "removed node", queries: 1 }],
    });
    expect(((await get(o, "/relay/metrics/breakdown?range=90d")).body["topics"] as unknown[])).toHaveLength(3);
    expect((await get(o, "/relay/metrics/by-team?range=7d")).body).toEqual([
      { name: "Engineering", queries: 3 }, { name: "Ops", queries: 2 }, { name: "Zebra", queries: 0 },
    ]);
  });

  it("are the workspace admins' and the owner's only", async () => {
    const o = await org();
    expect((await get(o, "/relay/metrics/breakdown", o.ann)).status).toBe(403);
    expect((await get(o, "/relay/metrics/breakdown", o.owner)).status).toBe(200);
    expect((await get(o, "/relay/metrics/by-team", crypto.randomUUID())).status).toBe(404);
  });

  it("are cleared by an admin, who is told how many events went", async () => {
    const o = await org();
    await o.stub.rollup(o.orgId, [event(o.ann), event(o.bob)]);
    expect((await get(o, "/relay/metrics", o.ann, "DELETE")).status).toBe(403);
    expect((await get(o, "/relay/metrics", o.admin, "DELETE")).body).toEqual({ cleared: true, deleted: 2 });
    expect((await get(o, "/relay/metrics/breakdown")).body).toEqual({ topics: [], per_node: [] });
  });
});

describe("the daily chart", () => {
  const DAY = 24 * HOUR_MS;
  const today = () => new Date().toISOString().slice(0, 10);

  it("lists every UTC day of the range, oldest first, the empty ones as zeros", async () => {
    const o = await org();
    const midday = Math.floor(Date.now() / DAY) * DAY + 12 * HOUR_MS;
    await o.stub.rollup(o.orgId, [
      event(o.ann), event(o.bob, { outcome: "no_results" }), event(o.bob, { outcome: "error" }),
      event(o.ann, { ts: midday - 2 * DAY, outcome: "timeout" }), event(o.ann, { ts: midday - 40 * DAY }),
    ]);
    const week = await get(o, "/relay/metrics/daily?range=7d");
    expect(week.status).toBe(200);
    const days = week.body as unknown as { day: string; total: number; successful: number; failed: number }[];
    expect(days).toHaveLength(8);
    expect(days.at(-1)).toEqual({ day: today(), total: 3, successful: 2, failed: 1 });
    expect(days.at(-3)).toEqual({ day: new Date(midday - 2 * DAY).toISOString().slice(0, 10), total: 1, successful: 0, failed: 1 });
    expect(days.filter((d) => d.total === 0)).toHaveLength(6);
    expect(days.map((d) => d.day)).toEqual([...days.map((d) => d.day)].sort());
    expect(Object.keys(days[0] ?? {}).sort()).toEqual(["day", "failed", "successful", "total"]);
    expect((await get(o, "/relay/metrics/daily?range=30d")).body).toHaveLength(31);
    // 30d is the default.
    expect((await get(o, "/relay/metrics/daily")).body).toHaveLength(31);
  });

  it("covers the 24-hour window with yesterday and today, whatever the hour", async () => {
    const o = await org();
    const now = Date.UTC(2026, 10, 3, 9, 15);
    await o.stub.rollup(o.orgId, [event(o.ann, { ts: Date.UTC(2026, 10, 2, 8, 30) }), event(o.ann, { ts: Date.UTC(2026, 10, 2, 9, 5) })]);
    const counted = await runInDurableObject(o.stub, (_i: OrgDO, s) => dailyCounts(s.storage.sql, "24h", now));
    // 08:30 yesterday is before the window (it starts at 09:00), 09:05 is in it.
    expect(counted).toEqual([
      { day: "2026-11-02", total: 1, successful: 1, failed: 0 },
      { day: "2026-11-03", total: 0, successful: 0, failed: 0 },
    ]);
    expect(await runInDurableObject(o.stub, (_i: OrgDO, s) => dailyCounts(s.storage.sql, "24h", Date.UTC(2026, 10, 3, 0, 0)))).toHaveLength(2);
  });

  it("is an admin's, for the three ranges only", async () => {
    const o = await org();
    expect(await get(o, "/relay/metrics/daily", o.ann)).toEqual({ status: 403, body: { detail: "Admin role required" } });
    expect((await get(o, "/relay/metrics/daily", o.owner)).status).toBe(200);
    expect((await get(o, "/relay/metrics/daily", crypto.randomUUID())).status).toBe(404);
    for (const range of ["90d", "1h", "", "forever"]) {
      expect(await get(o, `/relay/metrics/daily?range=${range}`)).toEqual({
        status: 422, body: { detail: [{ loc: ["query", "range"], msg: "Input should be '24h', '7d' or '30d'", type: "literal_error" }] },
      });
    }
  });
});
