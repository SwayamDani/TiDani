// The admin API on OrgDO (P4.8) against admin_api.json: the conversation recorded from the
// server, replayed against the control Worker as the gateway forwards it (the caller in
// X-Swarm-* headers). Each scenario seeds its world into a fresh OrgDO; every answer must be
// the server's, except 422 bodies (FastAPI's own format), which are judged by status only.

import { CONNECT_TYPE, encodePublicKey, NODE_API_AUDIENCE, toBase64Url } from "@swarm/crypto";
import { runInDurableObject } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { describe, expect, it } from "vitest";
import V from "../../../../shared/src/swarm_contracts/data/vectors/admin_api.json";
import type { OrgDO } from "../src/org.ts";
import { account } from "./helpers.ts";

type World = (typeof V.worlds)["acme"];
type Step = { as: string; method: string; path: string; body?: unknown; capture?: Record<string, string>; status: number; response: unknown };

const MISSING = "00000000-0000-4000-8000-000000000000";
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const TIME = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z$/;

/** Each node's device key, by node id: a node signs its own calls since P7. */
const deviceKeys = new Map<string, CryptoKeyPair>();
const utf8 = (text: string) => new TextEncoder().encode(text);

/** What a node sends for one call: a token for the API audience, signed by its device key. */
async function nodeToken(orgId: string, nodeId: string): Promise<string> {
  const key = deviceKeys.get(nodeId);
  if (key === undefined) throw new Error("no device key");
  const now = Math.floor(Date.now() / 1000);
  const h = toBase64Url(utf8(JSON.stringify({ alg: "EdDSA", typ: CONNECT_TYPE })));
  const p = toBase64Url(utf8(JSON.stringify({ aud: NODE_API_AUDIENCE, sub: nodeId, org: orgId, jti: crypto.randomUUID().replace(/-/g, ""), iat: now, exp: now + 60 })));
  const signature = await crypto.subtle.sign("Ed25519", key.privateKey, utf8(`${h}.${p}`));
  return `${h}.${p}.${toBase64Url(new Uint8Array(signature))}`;
}

async function seed(world: World): Promise<Map<string, string>> {
  const ids = new Map<string, string>([["missing", MISSING]]);
  const id = (label: string) => {
    if (!ids.has(label)) ids.set(label, crypto.randomUUID());
    return ids.get(label) as string;
  };
  for (const label of [world.owner, "mallory", ...Object.keys(world.members)]) await account(id(label), email(label, ids));
  const orgId = id("org");
  const org = env.ORG.getByName(`org:${orgId}`);
  await org.create(orgId, { name: "acme", ownerUserId: id(world.owner) });
  // On OrgDO, as every org is from P7: NodeDO takes its nodes' keys from there.
  await env.DIRECTORY.prepare("INSERT INTO org_index (org_id, flags) VALUES (?, '{\"org\":\"orgdo\"}')").bind(orgId).run();
  const publicKeys = new Map<string, string>();
  for (const n of world.nodes) {
    const pair = (await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"])) as CryptoKeyPair;
    deviceKeys.set(id(n.id), pair);
    publicKeys.set(id(n.id), encodePublicKey(new Uint8Array((await crypto.subtle.exportKey("raw", pair.publicKey)) as ArrayBuffer)));
  }
  await runInDurableObject(org, (_i: OrgDO, state) => {
    const sql = state.storage.sql;
    for (const [label, m] of Object.entries(world.members)) {
      sql.exec("INSERT INTO members (user_id, role, clearance, created_at) VALUES (?, ?, ?, 0)", id(label), m.role, m.clearance);
    }
    const paths = new Map<string, string>();
    for (const t of world.teams) {
      const path = t.parent === null ? id(t.id) : `${paths.get(t.parent) ?? ""}.${id(t.id)}`;
      paths.set(t.id, path);
      sql.exec("INSERT INTO teams (id, name, parent_id, level, path, created_at) VALUES (?, ?, ?, ?, ?, 0)",
        id(t.id), t.name, t.parent === null ? null : id(t.parent), t.level, path);
    }
    for (const m of world.team_members) {
      sql.exec("INSERT INTO team_members (team_id, user_id, role, clearance, added_at) VALUES (?, ?, ?, ?, 0)", id(m.team), id(m.user), m.role, m.clearance);
    }
    for (const n of world.nodes) {
      sql.exec("INSERT INTO nodes (id, name, owner_user_id, scope, floor, status, device_public_key, created_at) VALUES (?, ?, ?, ?, ?, 'active', ?, 0)",
        id(n.id), n.name, id(n.owner), n.scope, n.floor, publicKeys.get(id(n.id)) ?? null);
      for (const team of n.teams) sql.exec("INSERT INTO team_nodes (team_id, node_id) VALUES (?, ?)", id(team), id(n.id));
    }
  });
  // Seated as invites seat people: an audit line names them by id, and reading it needs their sealed address.
  for (const [label, m] of Object.entries(world.members)) {
    await org.people(orgId, { userId: id(world.owner), email: email(world.owner, ids) }, {
      op: "add", person: { userId: id(label), email: email(label, ids), role: m.role as "admin" | "user", clearance: m.clearance, activated: true },
    });
  }
  return ids;
}

function fill(value: unknown, names: Map<string, string>): unknown {
  if (typeof value === "string") return value.replace(/\{\{(\w+)\}\}/g, (_m, name: string) => names.get(name) ?? `{{${name}}}`);
  if (Array.isArray(value)) return value.map((v) => fill(v, names));
  if (typeof value === "object" && value !== null) return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, fill(v, names)]));
  return value;
}

/** `actual` as the recording writes it: known ids and emails as {{label}}, other ids as <uuid>, times (and reported_at) as <time>, a history id as <id>. */
function abstract(value: unknown, labels: Map<string, string>, key = ""): unknown {
  if (typeof value === "string") {
    const label = labels.get(value);
    if (label !== undefined) return `{{${label}}}`;
    if (TIME.test(value)) return "<time>";
    return UUID.test(value) ? "<uuid>" : value;
  }
  if (typeof value === "number" && Number.isInteger(value) && key === "id") return "<id>";
  // When the node last reported (applied.reported_at): epoch ms, written as a time.
  if (typeof value === "number" && key === "reported_at") return "<time>";
  if (Array.isArray(value)) return value.map((v) => abstract(v, labels));
  if (typeof value === "object" && value !== null) return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, abstract(v, labels, k)]));
  return value;
}

const email = (label: string, ids: Map<string, string>) => `${label}-${(ids.get(label) ?? "").slice(0, 8)}@admin-api.example.test`;

function at(value: unknown, path: string): string {
  let v: unknown = value;
  for (const part of path.split(".")) v = Array.isArray(v) ? v[Number(part)] : (v as Record<string, unknown>)[part];
  return String(v);
}

describe("the admin API on OrgDO answers as the server does", () => {
  it.each(V.scenarios)("$name", async (scenario) => {
    const world = V.worlds[scenario.world as "acme"];
    const ids = await seed(world);
    const names = new Map(ids);
    for (const label of [world.owner, ...Object.keys(world.members), "mallory"]) names.set(`${label}_email`, email(label, ids));
    const orgId = ids.get("org") ?? "";
    for (const [i, step] of (scenario.steps as Step[]).entries()) {
      // As the gateway forwards it: a person's token, or a node's (its name, for its own pulls).
      const node = step.as.startsWith("node:") ? world.nodes.find((n) => n.name === step.as.slice("node:".length)) : undefined;
      const who = node?.owner ?? step.as;
      const headers: Record<string, string> = {
        "X-Swarm-User": ids.get(who) ?? "", "X-Swarm-Org": orgId, "X-Swarm-Email": email(who, ids), "X-Swarm-Epoch": "0", "Content-Type": "application/json",
      };
      if (node !== undefined) {
        // As the gateway forwards a node's own call: its ids, and its signed token.
        headers["X-Swarm-Node"] = ids.get(node.id) ?? "";
        headers["Authorization"] = `Bearer ${await nodeToken(orgId, ids.get(node.id) ?? "")}`;
      }
      const init: RequestInit = { method: step.method, headers };
      if (step.body !== undefined) init.body = JSON.stringify(fill(step.body, names));
      const response = await exports.default.fetch(`https://control.internal${String(fill(step.path, names))}`, init);
      const text = await response.text();
      const body: unknown = text === "" ? null : JSON.parse(text);
      if (response.status === 200) for (const [name, path] of Object.entries(step.capture ?? {})) names.set(name, at(body, path));
      const labels = new Map([...names].map(([k, v]) => [v, k]));
      const where = `step ${String(i)}: ${step.as} ${step.method} ${step.path}`;
      expect(response.status, where).toBe(step.status);
      if (step.status !== 422) expect(abstract(body, labels), where).toEqual(step.response);
    }
  });

  it("answers a delete from someone in no workspace as its neighbours do (the server's is a 500)", async () => {
    const ids = await seed(V.worlds.acme);
    const response = await exports.default.fetch(`https://control.internal/relay/teams/${ids.get("sales") ?? ""}`, {
      method: "DELETE",
      headers: { "X-Swarm-User": ids.get("mallory") ?? "", "X-Swarm-Org": ids.get("org") ?? "", "X-Swarm-Email": "m@x.test", "X-Swarm-Epoch": "0" },
    });
    expect(response.status).toBe(404);
    expect(await response.json()).toEqual({ detail: "No workspace for this account" });
  });
});
