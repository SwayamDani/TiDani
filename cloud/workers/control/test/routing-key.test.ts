// The workspace routing key (RFC 0002 §9.3): made once per org and sealed, rotated on an
// operator's request, sent to a node on connect and on rotation, and never in a log or an API answer.

import { decodeBase64Url, nodeRoutingV3 } from "@swarm/contracts";
import { createExecutionContext, runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AdminApi } from "../src/admin-api.ts";
import { accountByIndex, emailIndex } from "../src/directory.ts";
import type { OrgDO } from "../src/org.ts";
import type { RouterDO } from "../src/router.ts";
import { opened, registeredNode, until } from "./helpers.ts";
import { filterKey, hex, profileV3, tokenizer } from "./routing-lab.ts";

const KEY_ID = /^rk-[0-9a-f]{16}$/;

async function newOrg() {
  const orgId = crypto.randomUUID();
  const org = env.ORG.getByName(`org:${orgId}`);
  await org.create(orgId, { name: "Acme", ownerUserId: crypto.randomUUID() });
  return { orgId, org, router: env.ROUTER.getByName(`router:${orgId}`) };
}

type Org = Awaited<ReturnType<typeof newOrg>>;

const rows = <T>(org: Org["org"], statement: string, ...args: (string | number)[]) =>
  runInDurableObject(org, (_i: OrgDO, s) => s.storage.sql.exec<Record<string, SqlStorageValue>>(statement, ...args).toArray() as unknown as T[]);

const routerKeyId = (router: Org["router"]) =>
  runInDurableObject(router, (_i: RouterDO, s) => s.storage.sql.exec<{ routing_key_id: string | null }>("SELECT routing_key_id FROM state").one().routing_key_id);

async function connect(orgId: string) {
  const node = await registeredNode(orgId);
  const end = opened(await node.connect(await node.token()));
  await until(() => end.received.length === 3);
  return { node, end };
}

const keyFrames = (end: { received: Record<string, unknown>[] }) => end.received.filter((f) => f["type"] === "routing_key");

describe("the key", () => {
  it("is 32 bytes in base64url without padding, with an id of rk- and 16 hex digits", async () => {
    const { orgId, org } = await newOrg();
    const key = await org.routingKey(orgId, null);
    expect(key?.keyId).toMatch(KEY_ID);
    expect(key?.key).toMatch(/^[A-Za-z0-9_-]{43}$/);
    expect(decodeBase64Url(key?.key ?? "")?.length).toBe(32);
  });

  it("is the same key on a second call, and one row when two first calls are concurrent", async () => {
    const { orgId, org } = await newOrg();
    const [a, b] = await Promise.all([org.routingKey(orgId, null), org.routingKey(orgId, null)]);
    expect(a).toEqual(b);
    expect(await org.routingKey(orgId, null)).toEqual(a);
    expect(await rows(org, "SELECT key_id, state FROM routing_keys")).toEqual([{ key_id: a?.keyId, state: "active" }]);
  });

  it("is stored sealed: key_enc is a v2 envelope holding neither the key nor its hex", async () => {
    const { orgId, org } = await newOrg();
    const key = await org.routingKey(orgId, null);
    const [row] = await rows<{ key_enc: string }>(org, "SELECT key_enc FROM routing_keys");
    const raw = decodeBase64Url(key?.key ?? "") ?? new Uint8Array();
    expect(row?.key_enc.startsWith("v2:")).toBe(true);
    expect(row?.key_enc).not.toContain(key?.key);
    expect(row?.key_enc).not.toContain(hex(raw));
    expect(row?.key_enc).not.toContain(btoa(String.fromCharCode(...raw)));
  });

  it("is not given to a node that is unknown, inactive or without a device key", async () => {
    const { orgId, org } = await newOrg();
    const live = await registeredNode(orgId);
    expect((await org.routingKey(orgId, live.id))?.keyId).toMatch(KEY_ID);
    expect(await org.routingKey(orgId, crypto.randomUUID())).toBeNull();
    const inactive = await registeredNode(orgId);
    await runInDurableObject(org, (_i: OrgDO, s) => { s.storage.sql.exec("UPDATE nodes SET status = 'inactive' WHERE id = ?", inactive.id); });
    expect(await org.routingKey(orgId, inactive.id)).toBeNull();
    const keyless = await registeredNode(orgId);
    await runInDurableObject(org, (_i: OrgDO, s) => { s.storage.sql.exec("UPDATE nodes SET device_public_key = NULL WHERE id = ?", keyless.id); });
    expect(await org.routingKey(orgId, keyless.id)).toBeNull();
  });
});

describe("rotation", () => {
  async function withNodes() {
    const o = await newOrg();
    const nodes = [await registeredNode(o.orgId), await registeredNode(o.orgId)];
    const gone = await registeredNode(o.orgId);
    await runInDurableObject(o.org, (_i: OrgDO, s) => { s.storage.sql.exec("UPDATE nodes SET status = 'inactive' WHERE id = ?", gone.id); });
    const before = await o.org.routingKey(o.orgId, null);
    if (before === null) throw new Error("no key");
    return { ...o, nodes, before };
  }

  it("makes a new id and key, retires the old row and drops its sealed value", async () => {
    const { orgId, org, before } = await withNodes();
    const { keyId } = await org.rotateRoutingKey(orgId, "ops");
    const after = await org.routingKey(orgId, null);
    expect(keyId).toMatch(KEY_ID);
    expect(after?.keyId).toBe(keyId);
    expect(keyId).not.toBe(before.keyId);
    expect(after?.key).not.toBe(before.key);
    const stored = await rows<{ key_id: string; state: string; key_enc: string | null; retired_at: number | null }>(org, "SELECT key_id, state, key_enc, retired_at FROM routing_keys ORDER BY created_at, rowid");
    expect(stored.map((r) => [r.key_id, r.state, r.key_enc === null])).toEqual([[before.keyId, "retired", true], [keyId, "active", false]]);
    expect(stored[0]?.retired_at).toEqual(expect.any(Number));
    expect((await org.routingKeyIds(orgId)).map((r) => [r.key_id, r.state]).sort()).toEqual([[before.keyId, "retired"], [keyId, "active"]].sort());
  });

  it("queues one routing_key effect per active node, naming the new id and carrying no key, and audits it", async () => {
    const { orgId, org, nodes, before } = await withNodes();
    const done = await runInDurableObject(org, async (instance: OrgDO, s) => {
      // Read in the same turn: the alarm delivers (and deletes) these as soon as it runs.
      const { keyId } = await instance.rotateRoutingKey(orgId, "ops");
      return {
        keyId,
        queued: s.storage.sql.exec<{ target: string; payload: string }>("SELECT target, payload FROM outbox WHERE kind = 'routing_key' ORDER BY target").toArray(),
      };
    });
    expect(done.queued.map((q) => q.target)).toEqual(nodes.map((n) => `node:${orgId}:${n.id}`).sort());
    for (const q of done.queued) expect(JSON.parse(q.payload)).toEqual({ key_id: done.keyId });
    const after = await org.routingKey(orgId, null);
    for (const q of done.queued) {
      expect(q.payload).not.toContain(after?.key);
      expect(q.payload).not.toContain(before.key);
    }
    const audit = await rows<{ category: string; detail: string; actor: string }>(org, "SELECT category, detail, actor FROM audit WHERE action = 'routing_key_rotated'");
    expect(audit).toHaveLength(1);
    expect(audit[0]).toMatchObject({ category: "security", actor: "ops" });
    expect(JSON.parse(audit[0]?.detail ?? "{}")).toEqual({ key_id: done.keyId });
    expect(audit[0]?.detail).not.toContain(after?.key);
  });

  it("reaches the router with the alarm: RouterDO's routing_key_id is the new id", async () => {
    const { orgId, org, router } = await withNodes();
    await runDurableObjectAlarm(org);
    await until(async () => (await routerKeyId(router)) !== null);
    const { keyId } = await org.rotateRoutingKey(orgId, "ops");
    await runDurableObjectAlarm(org);
    await until(async () => (await routerKeyId(router)) === keyId);
  });

  it("sends a connected node the new key in a second routing_key frame once the alarm delivers the effect", async () => {
    const { orgId, org } = await newOrg();
    const { end } = await connect(orgId);
    const first = nodeRoutingV3.RoutingKeySchema.parse(keyFrames(end)[0]);
    await org.rotateRoutingKey(orgId, "ops");
    // Fire the org's alarm until the effect lands: on a slow machine the first run can find the
    // delivery not yet due, and a single run then never sends the frame.
    await until(async () => {
      await runDurableObjectAlarm(org);
      return keyFrames(end).length === 2;
    }, 10_000);
    const second = nodeRoutingV3.RoutingKeySchema.parse(keyFrames(end)[1]);
    const now = await org.routingKey(orgId, null);
    expect(second).toEqual({ v: 2, type: "routing_key", key_id: now?.keyId, key: now?.key, profile_version: 3 });
    expect(second.key_id).not.toBe(first.key_id);
    expect(second.key).not.toBe(first.key);
    // Once: the delivery is acknowledged and not repeated.
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(keyFrames(end)).toHaveLength(2);
  }, 20_000);

  it("through AdminApi: an operator's rotation answers the new id only, and an unknown org nothing", async () => {
    const { orgId, org } = await newOrg();
    await env.DIRECTORY.prepare("INSERT INTO org_index (org_id, flags, owner_user_id, plan) VALUES (?, '{\"org\":\"orgdo\"}', ?, 'starter')").bind(orgId, crypto.randomUUID()).run();
    const api = new AdminApi(createExecutionContext(), env);
    const before = await org.routingKey(orgId, null);
    const answer = await api.rotateRoutingKey("ops@example.com", orgId);
    expect(Object.keys(answer ?? {})).toEqual(["key_id"]);
    expect(answer?.key_id).toMatch(KEY_ID);
    expect(answer?.key_id).not.toBe(before?.keyId);
    expect((await org.routingKey(orgId, null))?.keyId).toBe(answer?.key_id);
    const audit = await rows<{ actor: string }>(org, "SELECT actor FROM audit WHERE action = 'routing_key_rotated'");
    expect(audit).toEqual([{ actor: "platform_operator" }]);
    expect(await api.rotateRoutingKey("ops@example.com", crypto.randomUUID())).toBeNull();
    expect(await api.rotateRoutingKey("ops@example.com", "not-a-uuid")).toBeNull();
  });
});

describe("connecting", () => {
  it("sends node_config, then routing_key (the org's key, profile_version 3), then manifest_version", async () => {
    const { orgId, org } = await newOrg();
    const { end } = await connect(orgId);
    expect(end.received.map((f) => f["type"])).toEqual(["node_config", "routing_key", "manifest_version"]);
    const frame = nodeRoutingV3.RoutingKeySchema.parse(end.received[1]);
    const key = await org.routingKey(orgId, null);
    expect(frame).toEqual({ v: 2, type: "routing_key", key_id: key?.keyId, key: key?.key, profile_version: 3 });
  });

  it("sends the same key on a later connect of another node of the org", async () => {
    const { orgId } = await newOrg();
    const a = await connect(orgId);
    const b = await connect(orgId);
    expect(keyFrames(a.end)).toEqual(keyFrames(b.end));
  });
});

describe("never logged", () => {
  let logged: string[] = [];
  beforeEach(() => {
    logged = [];
    for (const level of ["log", "info", "warn", "error", "debug"] as const) {
      vi.spyOn(console, level).mockImplementation((...args: unknown[]) => { logged.push(args.map(String).join(" ")); });
    }
  });
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("holds across connect, a v3 profile, a routed question with a gate term, and a rotation", async () => {
    const tok = tokenizer();
    const question = "Where is invoice INV-2030-00417 filed, and what does get_user_by_id return?";
    const terms = tok.gateTerms(question);
    expect(terms).toContain("inv-2030-00417");
    const { orgId, org, router } = await newOrg();
    const { node, end } = await connect(orgId);
    const first = await org.routingKey(orgId, null);
    if (first === null) throw new Error("no key");
    const raw = decodeBase64Url(first.key) ?? new Uint8Array();

    const profile = profileV3(raw, first.keyId, [{ lo: "A", hi: "B", axes: [0], terms, names: ["report.pdf"] }], tok.version);
    end.ws.send(JSON.stringify(profile));
    // A refused frame is logged too (node_profile_refused): without what it held.
    end.ws.send(JSON.stringify({ ...profile, bands: [{ ...profile.bands[0], centroids: Array.from({ length: 17 }, () => ({ c: "AAAAAA", n: 20 })) }] }));
    await until(async () => (await router.node(orgId, node.id))?.profile?.model === "m");
    await router.apply(orgId, {
      source: `org:${orgId}`, seq: 1_000_000, kind: "routing_metadata",
      payload: { mode: "shadow", routingKeyId: first.keyId, nodes: [{ id: node.id, teams: [], description: "" }], teams: [] },
    });
    const route = await router.route(orgId, question, { model: "m", question: [1, 0, 0, 0], nodes: [{ nodeId: node.id, level: "B" }], teams: ["t"], mentionsSource: false, fileTypes: [] });
    expect(route.gated).toEqual({ [node.id]: "terms" });

    const { keyId } = await org.rotateRoutingKey(orgId, "ops");
    await runDurableObjectAlarm(org);
    await until(() => keyFrames(end).length === 2);
    const second = await org.routingKey(orgId, null);
    expect(second?.keyId).toBe(keyId);

    // That the capture saw the Workers at all.
    expect(logged.some((l) => l.includes("routing_key_created"))).toBe(true);
    expect(logged.some((l) => l.includes("routing_key_rotated"))).toBe(true);
    expect(logged.some((l) => l.includes("node_profile_refused"))).toBe(true);

    const secrets = new Map<string, string>([["question", question], ["question lowered", question.toLowerCase()], ["first key", first.key], ["first key hex", hex(raw)]]);
    for (const term of terms) secrets.set(`gate term ${term}`, term);
    secrets.set("gate term capitals", "INV-2030-00417");
    const rotated = decodeBase64Url(second?.key ?? "") ?? new Uint8Array();
    secrets.set("second key", second?.key ?? "");
    secrets.set("second key hex", hex(rotated));
    for (const [name, key] of [["first", raw], ["second", rotated]] as const) {
      for (const kind of ["terms", "names"] as const) {
        const fk = filterKey(key, kind, "A", "B");
        secrets.set(`${name} ${kind} filter key hex`, hex(fk));
        secrets.set(`${name} ${kind} filter key`, btoa(String.fromCharCode(...fk)));
      }
    }
    for (const [name, secret] of secrets) {
      for (const line of logged) expect(line.includes(secret), `${name} in: ${line}`).toBe(false);
    }
  });
});

describe("no API answer carries it", () => {
  type Json = Record<string, unknown>;

  async function http(method: string, path: string, headers: Record<string, string> = {}, body?: unknown): Promise<{ status: number; text: string }> {
    const init: RequestInit = { method, headers: { "Content-Type": "application/json", ...headers } };
    if (body !== undefined) init.body = JSON.stringify(body);
    const r = await exports.default.fetch(`https://control.internal${path}`, init);
    return { status: r.status, text: await r.text() };
  }

  /** A workspace whose owner signed up, as people.test seats one. */
  async function workspace() {
    vi.spyOn(env.EMAIL, "send").mockResolvedValue({} as QueueSendResponse);
    const email = `owner-${crypto.randomUUID().slice(0, 8)}@example.com`;
    expect((await http("POST", "/auth/register", {}, { email, password: "correct horse" })).status).toBe(200);
    const userId = (await accountByIndex(env.DIRECTORY, await emailIndex(env, email)))?.user_id ?? "";
    const orgId = crypto.randomUUID();
    const org = env.ORG.getByName(`org:${orgId}`);
    await org.create(orgId, { name: "Acme", ownerUserId: userId });
    await env.DIRECTORY.prepare("INSERT INTO org_index (org_id, flags, owner_user_id, plan) VALUES (?, '{\"org\":\"orgdo\"}', ?, 'starter')").bind(orgId, userId).run();
    await env.DIRECTORY.prepare("UPDATE account_index SET org_id = ? WHERE user_id = ?").bind(orgId, userId).run();
    expect((await org.people(orgId, { userId, email }, { op: "add", person: { userId, email, role: "admin", clearance: "ZZ", activated: true } })).status).toBe(200);
    return { orgId, org, headers: { "X-Swarm-User": userId, "X-Swarm-Org": orgId, "X-Swarm-Email": email, "X-Swarm-Epoch": "0" } };
  }

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("holds for the admin routes, AdminApi, OrgDO's key list and the router's reads", async () => {
    const tok = tokenizer();
    const { orgId, org, headers } = await workspace();
    const router = env.ROUTER.getByName(`router:${orgId}`);
    const node = await registeredNode(orgId);
    const key = await org.routingKey(orgId, null);
    if (key === null) throw new Error("no key");
    const raw = decodeBase64Url(key.key) ?? new Uint8Array();
    const profile = profileV3(raw, key.keyId, [{ lo: "A", hi: "B", axes: [0], terms: tok.gateTerms("INV-2030-00417"), names: ["report.pdf"] }], tok.version);
    await router.apply(orgId, { source: `node:${orgId}:${node.id}`, seq: 1, kind: "node_profile", payload: { nodeId: node.id, frame: profile } });
    const bits = [profile.bands[0]?.terms?.bits ?? "", profile.bands[0]?.names?.bits ?? ""];
    expect(bits.every((b) => b.length > 20)).toBe(true);

    const api = new AdminApi(createExecutionContext(), env);
    const answers: [string, string][] = [
      ["router.node", JSON.stringify(await router.node(orgId, node.id))],
      ["router.status", JSON.stringify(await router.status(orgId))],
      ["routingKeyIds", JSON.stringify(await org.routingKeyIds(orgId))],
      ["AdminApi.org", JSON.stringify(await api.org("ops@example.com", orgId))],
      ["AdminApi.orgs", JSON.stringify(await api.orgs("ops@example.com"))],
      ["rotation", JSON.stringify(await api.rotateRoutingKey("ops@example.com", orgId))],
    ];
    for (const path of ["/relay/routing", "/relay/nodes", `/relay/nodes/node-${node.id.slice(0, 8)}/summary`, "/relay/logs"]) {
      const answer = await http("GET", path, headers);
      expect(answer.status, path).toBeLessThan(500);
      answers.push([path, answer.text]);
    }
    const wanted = (JSON.parse(answers[0]?.[1] ?? "null") as Json | null);
    expect(wanted?.["profile"]).toBeTruthy();
    const fresh = await org.routingKey(orgId, null);
    const secrets = [key.key, hex(raw), fresh?.key ?? "", ...bits];
    for (const kind of ["terms", "names"] as const) secrets.push(hex(filterKey(raw, kind, "A", "B")));
    for (const [name, text] of answers) {
      for (const secret of secrets) expect(text.includes(secret), `${name} carries ${secret.slice(0, 8)}`).toBe(false);
      expect(text, name).not.toMatch(/"bits"/);
    }
    // What the router keeps for display is the frame without its filters: centroids, no filter objects.
    expect(JSON.parse(answers[0]?.[1] ?? "{}")).toMatchObject({ profile: { v: 3, bands: [{ lo: "A", hi: "B", centroids: [{ n: 20 }] }] } });
    expect(JSON.stringify(wanted)).not.toMatch(/"terms"|"names"|key_id/);
  });
});
