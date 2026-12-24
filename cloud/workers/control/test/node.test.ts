// NodeDO in workerd: real SQLite, real sockets, the node's registration in its OrgDO.

import { runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { beforeEach, describe, expect, it } from "vitest";
import { grantLevel, MAX_IN_FLIGHT } from "../src/node.ts";
import type { OrgDO } from "../src/org.ts";
import { FakeNode, opened, until } from "./helpers.ts";

let ORG: string;
let node: FakeNode;

/** An org on OrgDO with `n` registered: its owner's node, active, with its device key. */
async function register(n: FakeNode, publicKey = n.publicKey): Promise<void> {
  const org = env.ORG.getByName(`org:${n.org}`);
  await runInDurableObject(org, (_i: OrgDO, s) => {
    s.storage.sql.exec(
      "INSERT INTO nodes (id, name, owner_user_id, scope, floor, status, device_public_key, created_at) VALUES (?, 'laptop', (SELECT owner_user_id FROM identity), 'company', 'C', 'active', ?, 0)",
      n.id, publicKey,
    );
  });
}

beforeEach(async () => {
  ORG = crypto.randomUUID();
  await env.ORG.getByName(`org:${ORG}`).create(ORG, { name: "Acme", ownerUserId: crypto.randomUUID() });
  node = await FakeNode.create(ORG);
  await register(node);
});

function grant(lvl: string): string {
  const payload = btoa(JSON.stringify({ lvl })).replace(/=+$/, "");
  return `eyJhbGciOiJFZERTQSJ9.${payload}.sig`;
}

function chunk(level: string, id: string): Record<string, unknown> {
  return { text: "Revenue rose 4%.", score: 0.8, source: "q3.pdf", chunk_id: id, level, vertical: "text" };
}

const stub = () => env.NODE.getByName(`node:${ORG}:${node.id}`);
const online = () => runInDurableObject(env.ORG.getByName(`org:${ORG}`), (_i: OrgDO, s) =>
  s.storage.sql.exec<{ online: number }>("SELECT online FROM presence WHERE node_id = ?", node.id).toArray()[0]?.online ?? null);

async function connected() {
  const end = opened(await node.connect(await node.token()));
  await until(() => end.received.length === 3);
  return end;
}

describe("connecting", () => {
  it("admits a node whose token its device key signed, tells it its config and rules' version, and marks it online", async () => {
    const end = await connected();
    expect(end.received).toEqual([
      { type: "node_config", v: 2, node_id: node.id, org_id: ORG, floor: "C", issuer: "swarm-server" },
      { type: "routing_key", v: 2, key_id: expect.stringMatching(/^rk-[0-9a-f]{16}$/) as string, key: expect.any(String) as string, profile_version: 3 },
      { type: "manifest_version", v: 2, version: 0 },
    ]);
    await until(async () => (await online()) === 1);
  });

  it("refuses the same token twice", async () => {
    const token = await node.token();
    expect((await node.connect(token)).status).toBe(101);
    expect((await node.connect(token)).status).toBe(403);
  });

  it("refuses a token another key signed, whatever its times", async () => {
    const other = await FakeNode.create(ORG);
    const forged = Object.assign(Object.create(Object.getPrototypeOf(other) as object) as FakeNode, other, { id: node.id });
    expect((await node.connect(await forged.token())).status).toBe(403);
    const past = Math.floor(Date.now() / 1000) - 600;
    expect((await node.connect(await forged.token({ iat: past, exp: past + 60 }))).status).toBe(403);
  });

  it("tells a node whose clock is off so, with 400 and a body a person can read", async () => {
    const behind = Math.floor(Date.now() / 1000) - 600;
    const response = await node.connect(await node.token({ iat: behind, exp: behind + 60 }));
    expect(response.status).toBe(400);
    const body = await response.json<{ code: string; skew_seconds: number; detail: string }>();
    expect(body.code).toBe("clock_skew");
    expect(Math.abs(body.skew_seconds + 600)).toBeLessThanOrEqual(2);
    expect(body.detail).toContain("behind");
  });

  it("refuses a node its org doesn't hold (403: register again)", async () => {
    const stranger = await FakeNode.create(ORG);
    expect((await stranger.connect(await stranger.token())).status).toBe(403);
  });

  it("refuses ids that are not canonical before any object is named", async () => {
    expect((await node.connect(await node.token(), ORG.toUpperCase())).status).toBe(403);
  });

  it("an object answers only for the node it was first used for", async () => {
    await stub().inFlight(ORG, node.id);
    const response = await stub().fetch("https://control.internal/relay/aligner", {
      headers: { Upgrade: "websocket", "Sec-WebSocket-Protocol": await node.token(), "X-Swarm-Org": ORG, "X-Swarm-Node": crypto.randomUUID() },
    });
    const again = await stub().fetch("https://control.internal/relay/aligner", {
      headers: { Upgrade: "websocket", "Sec-WebSocket-Protocol": await node.token(), "X-Swarm-Org": ORG, "X-Swarm-Node": node.id },
    });
    expect([response.status, again.status]).toContain(403);
  });

  it("answers the aligner's ping without waking anyone", async () => {
    const end = await connected();
    end.ws.send('{"type": "ping"}');
    end.ws.send(JSON.stringify({ type: "ping" }));
    await until(() => end.received.length === 5);
    expect(end.received.slice(3)).toEqual([{ type: "pong" }, { type: "pong" }]);
  });
});

describe("retrievals", () => {
  const ask = (requestId: string, lvl: string, timeoutMs = 2_000) =>
    stub().retrieve(ORG, node.id, { requestId, grant: grant(lvl), payload: { query: "q3 revenue" }, timeoutMs });

  it("drops results above the level of the retrieval's grant", async () => {
    const end = await connected();
    const id = crypto.randomUUID();
    const answer = ask(id, "B");
    await until(() => end.received.some((f) => f["type"] === "retrieve"));
    end.ws.send(JSON.stringify({ type: "retrieve_response", v: 2, request_id: id, ok: true, results: [chunk("A", "c1"), chunk("C", "c2"), chunk("B", "c3")] }));
    const result = await answer;
    if (!result.ok) throw new Error(result.error);
    expect((JSON.parse(result.json) as { results: { chunk_id: string }[] }).results.map((c) => c.chunk_id)).toEqual(["c1", "c3"]);
  });

  it("keeps match_state on an answer it rechecks", async () => {
    const end = await connected();
    const id = crypto.randomUUID();
    const answer = ask(id, "B");
    await until(() => end.received.some((f) => f["type"] === "retrieve"));
    end.ws.send(JSON.stringify({ type: "retrieve_response", v: 2, request_id: id, ok: true, results: [], match_state: "no_match" }));
    const result = await answer;
    if (!result.ok) throw new Error(result.error);
    expect(JSON.parse(result.json)).toMatchObject({ match_state: "no_match", results: [] });
  });

  it("ignores an answer to a retrieval it never sent", async () => {
    const end = await connected();
    end.ws.send(JSON.stringify({ type: "retrieve_response", v: 2, request_id: crypto.randomUUID(), ok: true, results: [chunk("A", "c1")] }));
    expect(await ask(crypto.randomUUID(), "A", 50)).toEqual({ ok: false, error: "deadline_exceeded" });
    expect(end.closed).toBeNull();
  });

  it(`answers backpressure past ${String(MAX_IN_FLIGHT)} retrievals in flight, and node_offline with no socket`, async () => {
    expect(await ask(crypto.randomUUID(), "A")).toEqual({ ok: false, error: "node_offline" });
    await connected();
    const pending = Array.from({ length: MAX_IN_FLIGHT }, () => ask(crypto.randomUUID(), "A", 500));
    await until(async () => (await stub().inFlight(ORG, node.id)) === MAX_IN_FLIGHT);
    expect(await ask(crypto.randomUUID(), "A")).toEqual({ ok: false, error: "backpressure" });
    await Promise.all(pending);
  });
});

describe("the node's own frames", () => {
  it("keeps node_stats and forwards nothing", async () => {
    const end = await connected();
    const stats = { type: "node_stats", bands: [{ lo: "A", hi: "B", files: { ".pdf": 3 } }] };
    end.ws.send(JSON.stringify(stats));
    await until(async () => (await stub().stats(ORG, node.id)) !== null);
    expect(await stub().stats(ORG, node.id)).toEqual({ v: 2, ...stats });
  });

  it("is marked offline in OrgDO when its socket closes, and closed with 4003 when revoked", async () => {
    const end = await connected();
    await until(async () => (await online()) === 1);
    await stub().apply(ORG, node.id, { source: `org:${ORG}`, seq: 1, kind: "revoke", payload: {} });
    await until(() => end.closed !== null);
    expect(end.closed?.code).toBe(4003);
    await until(async () => (await online()) === 0);
  });
});

describe("grantLevel", () => {
  it("reads the level a grant allows, and the lowest when it can't", () => {
    expect(String(grantLevel(grant("m")))).toBe("M");
    expect(String(grantLevel("not.a-jwt"))).toBe("A");
    expect(String(grantLevel(undefined))).toBe("A");
  });
});
