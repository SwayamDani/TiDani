// Access-rule edits carry the rules' version they were made against (expected_version, required):
// a stale one changes nothing and answers 409 with the current rules. The check and the write are
// one step inside NodeDO, so two edits racing on one version cannot both land. The node reports
// what it has applied and how its retag is going, which GET shows; "apply" asks it to pull now.

import { NODE_API_AUDIENCE } from "@swarm/crypto";
import { runInDurableObject } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { beforeEach, describe, expect, it } from "vitest";
import type { OrgDO } from "../src/org.ts";
import { account, FakeNode, opened, until } from "./helpers.ts";

let ORG: string;
let OWNER: string;
let node: FakeNode;

beforeEach(async () => {
  ORG = crypto.randomUUID();
  OWNER = crypto.randomUUID();
  await account(OWNER);
  await env.ORG.getByName(`org:${ORG}`).create(ORG, { name: "Acme", ownerUserId: OWNER });
  await env.DIRECTORY.prepare("INSERT INTO org_index (org_id, flags) VALUES (?, '{\"org\":\"orgdo\"}')").bind(ORG).run();
  node = await FakeNode.create(ORG);
  await runInDurableObject(env.ORG.getByName(`org:${ORG}`), (_i: OrgDO, s) => {
    s.storage.sql.exec("INSERT INTO members (user_id, role, clearance, created_at) VALUES (?, 'admin', 'N', 0)", OWNER);
    s.storage.sql.exec(
      "INSERT INTO nodes (id, name, owner_user_id, scope, floor, status, device_public_key, created_at) VALUES (?, 'laptop', ?, 'company', 'C', 'active', ?, 0)",
      node.id, OWNER, node.publicKey,
    );
  });
});

type Retag = { in_progress: boolean; done: number; total: number; target_version: number; failed: boolean };
type Applied = { version: number | null; reported_at: number | null; retag: Retag | null };
type Rules = { version: number; entries: { path: string; level: string }[]; unmatched: string[]; applied: Applied };
type Answer = { detail?: unknown; current?: Rules; pushed?: boolean; reason?: string } & Rules;

async function call(method: string, body?: unknown, path = "", user = OWNER): Promise<{ status: number; json: Answer }> {
  const response = await exports.default.fetch(`https://control.internal/relay/nodes/laptop/classifications${path}`, {
    method,
    headers: { "X-Swarm-User": user, "X-Swarm-Org": ORG, "X-Swarm-Email": `${user}@x.test`, "X-Swarm-Epoch": "0", "Content-Type": "application/json" },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  return { status: response.status, json: await response.json<Answer>() };
}

/** The node's own status report, signed with its device key. */
async function report(body: unknown): Promise<{ status: number; json: unknown }> {
  const response = await exports.default.fetch("https://control.internal/aligner/classifications/status", {
    method: "POST",
    headers: { "X-Swarm-Org": ORG, "X-Swarm-Node": node.id, Authorization: `Bearer ${await node.token({ aud: NODE_API_AUDIENCE })}`, "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  const text = await response.text();
  return { status: response.status, json: text === "" ? null : JSON.parse(text) as unknown };
}

const rule = (path: string, level = "B", extra: Record<string, unknown> = {}) => ({ path, level, ...extra });
const history = () => runInDurableObject(env.NODE.getByName(`node:${ORG}:${node.id}`), (_i, s) =>
  s.storage.sql.exec<{ n: number }>("SELECT count(*) AS n FROM classification_history").one().n);

describe("expected_version on POST", () => {
  it("applies when it matches and bumps the version", async () => {
    const first = await call("POST", rule("a.md", "B", { expected_version: 0 }));
    expect(first.json.version).toBe(1);
    const second = await call("POST", rule("b.md", "B", { expected_version: 1 }));
    expect(second.status).toBe(200);
    expect(second.json.version).toBe(2);
    expect(second.json.entries.map((e) => e.path).sort()).toEqual(["a.md", "b.md"]);
  });

  it("answers 409 with the current rules when stale, and changes nothing", async () => {
    await call("POST", rule("a.md", "B", { expected_version: 0 }));
    const rows = await history();
    const stale = await call("POST", rule("b.md", "B", { expected_version: 0 }));
    expect(stale.status).toBe(409);
    expect(stale.json.detail).toMatch(/nothing was saved/);
    expect(stale.json.current?.version).toBe(1);
    expect(stale.json.current?.entries.map((e) => e.path)).toEqual(["a.md"]);
    expect(await history()).toBe(rows);
    expect((await call("GET")).json.version).toBe(1);
  });

  it("is refused even when the edit itself would be a no-op", async () => {
    await call("POST", rule("a.md", "B", { expected_version: 0 }));
    expect((await call("POST", rule("a.md", "B", { expected_version: 5 }))).status).toBe(409);
  });

  it("is required: without it nothing is saved and the answer is 422", async () => {
    const missing = await call("POST", rule("a.md"));
    expect(missing).toEqual({ status: 422, json: { detail: [{ loc: ["body", "expected_version"], msg: "Field required", type: "missing" }] } });
    expect((await call("GET")).json.version).toBe(0);
  });

  it("refuses a malformed expected_version", async () => {
    for (const bad of ["1", -1, 1.5, null]) {
      const refused = await call("POST", rule("a.md", "B", { expected_version: bad }));
      expect(refused).toEqual({ status: 422, json: { detail: [{ loc: ["body", "expected_version"], msg: "Input should be a valid integer", type: "int_type" }] } });
    }
  });

  it("lets exactly one of two edits on the same version win", async () => {
    const results = await Promise.all([
      call("POST", rule("a.md", "B", { expected_version: 0 })),
      call("POST", rule("b.md", "B", { expected_version: 0 })),
    ]);
    expect(results.map((r) => r.status).sort()).toEqual([200, 409]);
    const now = await call("GET");
    expect(now.json.version).toBe(1);
    expect(now.json.entries).toHaveLength(1);
  });
});

describe("expected_version on PUT", () => {
  it("applies when it matches", async () => {
    const put = await call("PUT", { entries: [rule("a.md")], expected_version: 0 });
    expect(put.status).toBe(200);
    expect(put.json.version).toBe(1);
  });

  it("answers 409 with the current rules when stale, and changes nothing", async () => {
    await call("PUT", { entries: [rule("a.md")], expected_version: 0 });
    const rows = await history();
    const stale = await call("PUT", { entries: [rule("z.md")], expected_version: 0 });
    expect(stale.status).toBe(409);
    expect(stale.json.current?.entries.map((e) => e.path)).toEqual(["a.md"]);
    expect(await history()).toBe(rows);
    expect((await call("GET")).json.entries.map((e) => e.path)).toEqual(["a.md"]);
  });

  it("is required: without it nothing is saved and the answer is 422", async () => {
    const missing = await call("PUT", { entries: [rule("a.md")] });
    expect(missing).toEqual({ status: 422, json: { detail: [{ loc: ["body", "expected_version"], msg: "Field required", type: "missing" }] } });
    expect((await call("PUT", { entries: [rule("a.md")], expected_version: "0" })).status).toBe(422);
    expect((await call("GET")).json.entries).toEqual([]);
  });

  it("lets exactly one of two replaces on the same version win", async () => {
    const results = await Promise.all([
      call("PUT", { entries: [rule("a.md")], expected_version: 0 }),
      call("PUT", { entries: [rule("b.md")], expected_version: 0 }),
    ]);
    expect(results.map((r) => r.status).sort()).toEqual([200, 409]);
    expect((await call("GET")).json.version).toBe(1);
  });
});

describe("what the node has applied", () => {
  const progress = { in_progress: true, done: 3, total: 10, target_version: 1, last_error: null };

  it("is null until the node reports", async () => {
    expect((await call("GET")).json.applied).toEqual({ version: null, reported_at: null, retag: null });
  });

  it("is the version it reported and its retag, without the error's text", async () => {
    await call("POST", rule("a.md", "B", { expected_version: 0 }));
    const before = Date.now();
    expect((await report({ version: 1, unmatched: ["a.md"], retag: progress })).status).toBe(204);
    const { applied, unmatched } = (await call("GET")).json;
    expect(applied.version).toBe(1);
    expect(applied.reported_at).toBeGreaterThanOrEqual(before);
    expect(applied.retag).toEqual({ in_progress: true, done: 3, total: 10, target_version: 1, failed: false });
    expect(unmatched).toEqual(["a.md"]);

    await report({ version: 1, retag: { ...progress, in_progress: false, done: 10, last_error: "/home/me/secret.md: unreadable" } });
    const failed = (await call("GET")).json;
    expect(failed.applied.retag).toEqual({ in_progress: false, done: 10, total: 10, target_version: 1, failed: true });
    expect(JSON.stringify(failed)).not.toContain("secret");
    const stored = await runInDurableObject(env.NODE.getByName(`node:${ORG}:${node.id}`), (_i, s) =>
      JSON.stringify(s.storage.sql.exec("SELECT * FROM manifest_state").toArray()));
    expect(stored).not.toContain("secret");
  });

  it("shows a retag only for the current version: one towards an older version is over", async () => {
    await call("POST", rule("a.md", "B", { expected_version: 0 }));
    await report({ version: 0, retag: progress });
    expect((await call("GET")).json.applied.retag?.in_progress).toBe(true);
    await call("POST", rule("b.md", "B", { expected_version: 1 }));
    const after = (await call("GET")).json;
    expect(after.version).toBe(2);
    expect(after.applied).toMatchObject({ version: 0, retag: null });
    // A late report of the old retag still names version 1: it is kept, not shown.
    await report({ version: 1, retag: progress });
    expect((await call("GET")).json.applied).toMatchObject({ version: 1, retag: null });
  });

  it("accepts a report without retag, as before, and clears the last one", async () => {
    await call("POST", rule("a.md", "B", { expected_version: 0 }));
    await report({ version: 1, retag: progress });
    expect((await report({ version: 1, unmatched: [] })).status).toBe(204);
    expect((await call("GET")).json.applied).toMatchObject({ version: 1, retag: null });
  });

  it("ignores a version the rules never had, and refuses a malformed retag", async () => {
    expect((await report({ version: 7 })).status).toBe(204);
    expect((await call("GET")).json.applied.version).toBeNull();
    for (const retag of [{ ...progress, done: -1 }, { ...progress, in_progress: "yes" }, { ...progress, last_error: 5 }, { done: 1 }, []]) {
      expect((await report({ version: 0, retag })).status).toBe(422);
    }
  });
});

describe("apply now", () => {
  it("pushes the rules' version to the connected node", async () => {
    await call("POST", rule("a.md", "B", { expected_version: 0 }));
    const end = opened(await node.connect(await node.token()));
    await until(() => end.received.some((f) => f["type"] === "manifest_version"));
    end.received.length = 0;
    expect(await call("POST", undefined, "/apply")).toEqual({ status: 200, json: { pushed: true } });
    await until(() => end.received.length > 0);
    expect(end.received).toEqual([{ type: "manifest_version", v: 2, version: 1 }]);
    end.ws.close();
  });

  it("says the node is offline when it is not connected", async () => {
    expect(await call("POST", undefined, "/apply")).toEqual({ status: 200, json: { pushed: false, reason: "offline" } });
  });

  it("is for admins only", async () => {
    const member = crypto.randomUUID();
    await account(member);
    await runInDurableObject(env.ORG.getByName(`org:${ORG}`), (_i: OrgDO, s) => {
      s.storage.sql.exec("INSERT INTO members (user_id, role, clearance, created_at) VALUES (?, 'user', 'N', 0)", member);
    });
    expect(await call("POST", undefined, "/apply", member)).toEqual({ status: 403, json: { detail: "Admin role required" } });
  });

  it("answers 404 for a node the workspace does not have", async () => {
    const response = await exports.default.fetch("https://control.internal/relay/nodes/nowhere/classifications/apply", {
      method: "POST", headers: { "X-Swarm-User": OWNER, "X-Swarm-Org": ORG, "X-Swarm-Email": `${OWNER}@x.test`, "X-Swarm-Epoch": "0" },
    });
    expect(response.status).toBe(404);
  });
});
