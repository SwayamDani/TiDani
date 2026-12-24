// What P5 adds to OrgDO and NodeDO for a question: presence from the node's object, grants
// for connected nodes only, the role and levels a session starts with, the history keys
// handed to the person's own UserDO, and a retrieval QueryDO waits on.

import { parseClearance } from "@swarm/contracts";
import { runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import { HISTORY_PLACES, type OrgDO } from "../src/org.ts";
import { FakeNode, opened, until } from "./helpers.ts";
import { seed, V } from "./worlds.ts";

afterEach(() => {
  vi.restoreAllMocks();
});

const DEADLINE_MS = 120_000;

function sql<T>(org: DurableObjectStub<OrgDO>, body: (sql: SqlStorage) => T): Promise<T> {
  return runInDurableObject(org, (_i: OrgDO, state) => body(state.storage.sql));
}

async function world() {
  const s = await seed(V.worlds.acme, []);
  const id = (label: string) => s.ids.get(label) ?? "";
  const nodeIds = await sql(s.org, (q) => Object.fromEntries(q.exec<{ id: string; name: string }>("SELECT id, name FROM nodes").toArray().map((r) => [r.name, r.id])));
  return { ...s, id, nodeIds };
}

describe("authorize, for a session", () => {
  it("grants only connected nodes when asked, and keeps every reachable level for the watermark", async () => {
    const { orgId, org, id, nodeIds } = await world();
    const base = { userId: id("bob"), sessionId: crypto.randomUUID(), deadlineMs: DEADLINE_MS };
    const all = await org.authorize(orgId, base);
    expect((await org.authorize(orgId, { ...base, online: true })).eligible).toEqual([]);
    await org.presence(orgId, nodeIds["wiki"] ?? "", true, Date.now());
    const online = await org.authorize(orgId, { ...base, online: true, scope: "team" });
    expect(online.eligible).toEqual([]);
    expect(online.levels).toEqual(all.levels);
    expect(Object.keys(all.levels).sort()).toEqual(all.eligible.map((e) => e.nodeId).sort());
    expect((await org.authorize(orgId, { ...base, online: true })).eligible.map((e) => e.name)).toEqual(["wiki"]);
  });

  it("names the owner and workspace admins admin, everyone else member", async () => {
    const { orgId, org, id } = await world();
    const role = async (label: string) => (await org.authorize(orgId, { userId: id(label), sessionId: crypto.randomUUID(), deadlineMs: DEADLINE_MS })).role;
    const admin = Object.entries(V.worlds.acme.members).find(([, m]) => m.role === "admin")?.[0];
    const user = Object.entries(V.worlds.acme.members).find(([, m]) => m.role === "user")?.[0];
    if (admin === undefined || user === undefined) throw new Error("the world has an admin and a user");
    expect(await role(V.worlds.acme.owner)).toBe("admin");
    expect(await role(admin)).toBe("admin");
    expect(await role(user)).toBe("member");
  });
});

describe("presence", () => {
  it("takes the latest report only, and none for a node it doesn't hold", async () => {
    const { orgId, org, nodeIds } = await world();
    const wiki = nodeIds["wiki"] ?? "";
    const now = Date.now();
    await org.presence(orgId, wiki, true, now);
    await org.presence(orgId, wiki, false, now - 1_000); // a close that arrived after a reconnect
    await org.presence(orgId, crypto.randomUUID(), true, now);
    expect(await sql(org, (q) => q.exec("SELECT node_id, online FROM presence").toArray())).toEqual([{ node_id: wiki, online: 1 }]);
    await org.presence(orgId, wiki, false, now + 1);
    expect(await sql(org, (q) => q.exec("SELECT online FROM presence").one())).toEqual({ online: 0 });
  });
});

describe("seeding presence", () => {
  it("asks each node's NodeDO whether it is connected", async () => {
    const orgId = crypto.randomUUID();
    const org = env.ORG.getByName(`org:${orgId}`);
    await org.create(orgId, { name: "seed", ownerUserId: crypto.randomUUID() });
    const up = await FakeNode.create(orgId);
    const down = crypto.randomUUID();
    await sql(org, (q) => {
      q.exec("INSERT INTO nodes (id, name, owner_user_id, status, device_public_key, created_at) VALUES (?, 'up', ?, 'active', ?, 0)", up.id, crypto.randomUUID(), up.publicKey);
      q.exec("INSERT INTO nodes (id, name, owner_user_id, status, created_at) VALUES (?, 'down', ?, 'active', 0)", down, crypto.randomUUID());
      q.exec("INSERT INTO members (user_id, role, clearance, created_at) SELECT owner_user_id, 'user', 'A', 0 FROM nodes");
    });
    // Connected, but its report lost (a presence write that failed): the seed puts it right.
    opened(await up.connect(await up.token()));
    await until(async () => (await sql(org, (q) => q.exec<{ n: number }>("SELECT count(*) AS n FROM presence").one())).n === 1);
    await sql(org, (q) => q.exec("DELETE FROM presence"));
    expect(await org.seedPresence(orgId)).toEqual({ online: 1 });
    expect(await sql(org, (q) => q.exec("SELECT node_id, online FROM presence ORDER BY online").toArray()))
      .toEqual([{ node_id: down, online: 0 }, { node_id: up.id, online: 1 }]);
  });
});

describe("history keys", () => {
  it("are one DEK per place for the person, the same each time, and theirs alone", async () => {
    const { orgId, org, id } = await world();
    const bob = await org.historyKeys(orgId, id("bob"));
    expect(bob.map((k) => [k.purpose, k.subject, k.scope])).toEqual(HISTORY_PLACES.map((p) => [p, id("bob"), `org:${orgId}`]));
    expect((await org.historyKeys(orgId, id("bob"))).map((k) => k.id)).toEqual(bob.map((k) => k.id));
    const owner = await org.historyKeys(orgId, id(V.worlds.acme.owner));
    expect(owner.map((k) => k.id).some((k) => bob.some((b) => b.id === k))).toBe(false);
  });

  it("are refused for someone outside the workspace", async () => {
    const { orgId, org } = await world();
    await expect(Promise.resolve(org.historyKeys(orgId, crypto.randomUUID()))).rejects.toThrow("not a member");
  });
});

describe("a retrieval from QueryDO", () => {
  async function connected() {
    const orgId = crypto.randomUUID();
    const org = env.ORG.getByName(`org:${orgId}`);
    await org.create(orgId, { name: "retrieve", ownerUserId: crypto.randomUUID() });
    const node = await FakeNode.create(orgId);
    await sql(org, (q) => q.exec(
      "INSERT INTO nodes (id, name, owner_user_id, scope, floor, status, device_public_key, created_at) VALUES (?, 'laptop', ?, 'company', 'A', 'active', ?, 0)",
      node.id, crypto.randomUUID(), node.publicKey,
    ));
    await sql(org, (q) => q.exec("INSERT INTO members (user_id, role, clearance, created_at) SELECT owner_user_id, 'user', 'A', 0 FROM nodes"));
    const end = opened(await node.connect(await node.token()));
    await until(() => end.received.some((f) => f["type"] === "node_config"));
    const stub = env.NODE.getByName(`node:${orgId}:${node.id}`);
    return { orgId, org, node, end, stub };
  }

  const grant = (lvl: string) => `h.${btoa(JSON.stringify({ lvl })).replace(/=+$/, "")}.s`;
  const chunk = (level: string) => ({ chunk_id: `c-${level}`, level, score: 1, source: "a.md", text: level, vertical: "text", metadata: {} });

  it("reaches the node, and comes back with the node's frame, levels above the grant's dropped", async () => {
    const { orgId, org, node, end, stub } = await connected();
    await until(async () => (await sql(org, (q) => q.exec("SELECT online FROM presence").toArray())).length === 1);
    const requestId = crypto.randomUUID();
    const pending = stub.retrieve(orgId, node.id, { requestId, grant: grant("C"), payload: { query: "q" }, timeoutMs: 5_000 });
    await until(() => end.received.some((f) => f["type"] === "retrieve"));
    expect(end.received.find((f) => f["type"] === "retrieve")).toMatchObject({ request_id: requestId, grant: grant("C"), payload: { query: "q" } });
    end.ws.send(JSON.stringify({ type: "retrieve_response", v: 2, request_id: requestId, ok: true, results: [chunk("B"), chunk("D")], source_names: [] }));
    const answer = await pending;
    if (!answer.ok) throw new Error("expected the node's frame");
    const frame = JSON.parse(answer.json) as { results: { level: string }[] };
    expect(frame.results.map((c) => c.level)).toEqual([parseClearance("B")]);
    expect(await stub.inFlight(orgId, node.id)).toBe(0);
  });

  it("says why when there is no answer: the node gone, or too slow", async () => {
    const { orgId, node, end, stub } = await connected();
    const slow = await stub.retrieve(orgId, node.id, { requestId: crypto.randomUUID(), grant: grant("A"), payload: { query: "q" }, timeoutMs: 50 });
    expect(slow).toEqual({ ok: false, error: "deadline_exceeded" });
    const lost = stub.retrieve(orgId, node.id, { requestId: crypto.randomUUID(), grant: grant("A"), payload: { query: "q" }, timeoutMs: 5_000 });
    await until(() => end.received.filter((f) => f["type"] === "retrieve").length === 2);
    end.ws.close(1000, "bye");
    expect(await lost).toEqual({ ok: false, error: "node_offline" });
    expect(await stub.retrieve(orgId, node.id, { requestId: crypto.randomUUID(), grant: grant("A"), payload: { query: "q" }, timeoutMs: 50 }))
      .toEqual({ ok: false, error: "node_offline" });
  });

  it("frees the id when the socket can't take the frame, so the same id can be asked again", async () => {
    const { orgId, node, stub } = await connected();
    await runInDurableObject(stub, (_, state) => {
      for (const ws of state.getWebSockets()) ws.send = () => { throw new TypeError("dead socket"); };
    });
    const r = { requestId: crypto.randomUUID(), grant: grant("A"), payload: { query: "q" }, timeoutMs: 50 };
    expect(await stub.retrieve(orgId, node.id, r)).toEqual({ ok: false, error: "node_offline" });
    expect(await stub.inFlight(orgId, node.id)).toBe(0);
  });

  it("refuses what isn't a retrieval", async () => {
    const { orgId, node, stub } = await connected();
    await expect(Promise.resolve(stub.retrieve(orgId, node.id, { requestId: "not-an-id", grant: "g", payload: {}, timeoutMs: 50 }))).rejects.toThrow();
  });
});
