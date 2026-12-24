// OrgDO's schema (P4.1) in workerd: real SQLite, the rules it holds without the writer's help.

import { runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { beforeEach, describe, expect, it } from "vitest";
import { auditHash, GENESIS, type OrgDO } from "../src/org.ts";

let ORG: string;
let OWNER: string;
let org: DurableObjectStub<OrgDO>;

beforeEach(async () => {
  // Each test an org of its own: objects outlive a test.
  ORG = crypto.randomUUID();
  OWNER = crypto.randomUUID();
  org = env.ORG.getByName(`org:${ORG}`);
  await org.create(ORG, { name: "Acme", ownerUserId: OWNER });
});

/**
 * An RPC call as a plain promise. An RpcPromise pipelines any property read, so the ones
 * `expect(...).rejects` makes on it become calls of their own that reject unhandled.
 */
const call = <T>(p: PromiseLike<T>): Promise<T> => Promise.resolve(p);

/** Run `body` with the object's SQL, as only its own code could. */
function sql<T>(body: (sql: SqlStorage) => T): Promise<T> {
  return runInDurableObject(org, (_instance: OrgDO, state) => body(state.storage.sql));
}

const now = Date.now();

async function team(id: string, path: string, parent: string | null = null): Promise<void> {
  await sql((s) => s.exec("INSERT INTO teams (id, name, parent_id, path, created_at) VALUES (?, ?, ?, ?, ?)", id, id, parent, path, now));
}

describe("identity", () => {
  it("is set once, and the same create again is a no-op", async () => {
    await org.create(ORG, { name: "Acme", ownerUserId: OWNER });
    expect(await org.epoch(ORG)).toBe(0);
  });

  it("refuses another org, or another owner, on an object that has one", async () => {
    await expect(call(org.create(crypto.randomUUID(), { name: "Other", ownerUserId: OWNER }))).rejects.toThrow("not this org");
    await expect(call(org.create(ORG, { name: "Acme", ownerUserId: crypto.randomUUID() }))).rejects.toThrow("not this org");
  });

  it("refuses every call that names another org", async () => {
    await expect(call(org.epoch(crypto.randomUUID()))).rejects.toThrow("not this org");
    await expect(call(org.verifyAudit(crypto.randomUUID()))).rejects.toThrow("not this org");
  });

  it("refuses calls on an object that was never created", async () => {
    const id = crypto.randomUUID();
    await expect(call(env.ORG.getByName(`org:${id}`).epoch(id))).rejects.toThrow("not this org");
  });

  it("takes canonical ids only", async () => {
    const id = crypto.randomUUID();
    await expect(call(env.ORG.getByName(`org:${id}`).create(id.toUpperCase(), { name: "x", ownerUserId: OWNER }))).rejects.toThrow();
  });

  it("exposes no internals over RPC", async () => {
    const stub = org as unknown as Record<string, (...args: unknown[]) => Promise<unknown>>;
    for (const name of ["#audit", "audit", "identity", "archivedHead", "bumpEpoch"]) {
      await expect(Promise.resolve().then(() => stub[name]?.())).rejects.toThrow();
    }
  });
});

describe("schema", () => {
  it("is at its latest version, and migrating again changes nothing", async () => {
    expect(await sql((s) => s.exec<{ version: number }>("SELECT version FROM schema_version").one().version)).toBe(13);
  });

  it("refuses a role, a scope or a key that Postgres refuses", async () => {
    await expect(sql((s) => s.exec("INSERT INTO members (user_id, role, created_at) VALUES ('u', 'owner', 0)"))).rejects.toThrow();
    await expect(sql((s) => s.exec("INSERT INTO nodes (id, owner_user_id, scope, created_at) VALUES ('n', 'u', 'org', 0)"))).rejects.toThrow();
    await expect(sql((s) => s.exec("INSERT INTO nodes (id, owner_user_id, device_public_key, created_at) VALUES ('n', 'u', ?, 0)", "+".repeat(43)))).rejects.toThrow();
    await team("t", "t");
    await expect(sql((s) => s.exec("INSERT INTO team_members (team_id, user_id, role, added_at) VALUES ('t', 'u', 'owner', 0)"))).rejects.toThrow();
  });

  it("takes a device key in the wire form", async () => {
    await sql((s) => s.exec("INSERT INTO nodes (id, owner_user_id, device_public_key, created_at) VALUES ('n', 'u', ?, 0)", "aZ09_-".padEnd(43, "x")));
  });

  it("gives a node name to one node, a person any number of nodes, and a node a kind", async () => {
    await sql((s) => s.exec("INSERT INTO nodes (id, name, owner_user_id, created_at) VALUES ('n1', 'laptop', 'u1', 0), ('n2', NULL, 'u2', 0), ('n3', NULL, 'u3', 0)"));
    await expect(sql((s) => s.exec("INSERT INTO nodes (id, name, owner_user_id, created_at) VALUES ('n4', 'laptop', 'u4', 0)"))).rejects.toThrow();
    await sql((s) => s.exec("INSERT INTO nodes (id, owner_user_id, created_at) VALUES ('n5', 'u1', 0)"));
    await expect(sql((s) => s.exec("INSERT INTO nodes (id, owner_user_id, kind, created_at) VALUES ('n6', 'u1', 'robot', 0)"))).rejects.toThrow();
  });

  it("finds a subtree by its path range, and deleting a team takes its subtree, members and nodes", async () => {
    await team("a", "a");
    await team("b", "a.b", "a");
    await team("c", "a.b.c", "b");
    await team("ab", "ab");
    await sql((s) => {
      s.exec("INSERT INTO nodes (id, owner_user_id, created_at) VALUES ('n', 'u', 0)");
      s.exec("INSERT INTO team_nodes (team_id, node_id) VALUES ('c', 'n'), ('ab', 'n')");
      s.exec("INSERT INTO team_members (team_id, user_id, added_at) VALUES ('c', 'u', 0)");
    });
    const subtree = await sql((s) => s.exec<{ id: string }>(
      "SELECT id FROM teams WHERE path > ? || '.' AND path < ? || '/' ORDER BY path", "a", "a",
    ).toArray().map((r) => r.id));
    expect(subtree).toEqual(["b", "c"]);
    await sql((s) => s.exec("DELETE FROM teams WHERE id = 'a'"));
    expect(await sql((s) => s.exec<{ id: string }>("SELECT id FROM teams").toArray().map((r) => r.id))).toEqual(["ab"]);
    expect(await sql((s) => s.exec("SELECT * FROM team_members").toArray())).toEqual([]);
    expect(await sql((s) => s.exec<{ team_id: string; node_id: string }>("SELECT team_id, node_id FROM team_nodes").toArray())).toEqual([{ team_id: "ab", node_id: "n" }]);
  });

  it("never reparents a team", async () => {
    await team("a", "a");
    await team("b", "b");
    await expect(sql((s) => s.exec("UPDATE teams SET parent_id = 'a' WHERE id = 'b'"))).rejects.toThrow("reparented");
    await expect(sql((s) => s.exec("UPDATE teams SET path = 'a.b' WHERE id = 'b'"))).rejects.toThrow("reparented");
    await sql((s) => s.exec("UPDATE teams SET name = 'Finance', description = 'Money' WHERE id = 'b'"));
  });

  it("keeps one active KEK and one active grant key", async () => {
    await sql((s) => s.exec("INSERT INTO kek (version, wrapped, state, created_at) VALUES (1, 'w', 'active', 0)"));
    await expect(sql((s) => s.exec("INSERT INTO kek (version, wrapped, state, created_at) VALUES (2, 'w', 'active', 0)"))).rejects.toThrow();
    await sql((s) => s.exec("INSERT INTO grant_keys (kid, state, private_key_enc, public_key, created_at) VALUES ('gk-1', 'active', 'v2:x', 'p', 0)"));
    await expect(sql((s) => s.exec("INSERT INTO grant_keys (kid, state, private_key_enc, public_key, created_at) VALUES ('gk-2', 'active', 'v2:x', 'p', 0)"))).rejects.toThrow();
  });

  it("refuses a DEK under a KEK it does not have", async () => {
    await expect(sql((s) => s.exec("INSERT INTO data_keys (id, purpose, kek_version, wrapped, created_at) VALUES ('d', 'p', 9, 'w', 0)"))).rejects.toThrow();
  });
});

describe("audit", () => {
  it("starts with the org's creation, chained to genesis", async () => {
    expect(await org.verifyAudit(ORG)).toMatchObject({ ok: true, rows: 1, brokenAt: null });
    const row = await sql((s) => s.exec<{ seq: number; action: string; prev: string }>("SELECT seq, action, prev FROM audit").one());
    expect(row).toMatchObject({ seq: 1, action: "org_created", prev: GENESIS });
  });

  it("is append-only", async () => {
    await expect(sql((s) => s.exec("UPDATE audit SET actor = 'someone'"))).rejects.toThrow("append-only");
    await expect(sql((s) => s.exec("DELETE FROM audit"))).rejects.toThrow("append-only");
  });

  it("lets archived rows go, and only those, and the archive never moves back", async () => {
    const head = (await org.verifyAudit(ORG)).head;
    await expect(sql((s) => s.exec("UPDATE audit_archive SET pruned_seq = 1"))).rejects.toThrow("never past archived_seq");
    await sql((s) => s.exec("UPDATE audit_archive SET archived_seq = 1, head = ?", head));
    await sql((s) => s.exec("DELETE FROM audit WHERE seq <= 1"));
    await sql((s) => s.exec("UPDATE audit_archive SET pruned_seq = 1, pruned_head = ?", head));
    await expect(sql((s) => s.exec("UPDATE audit_archive SET archived_seq = 0"))).rejects.toThrow("forward");
    await expect(sql((s) => s.exec("UPDATE audit_archive SET pruned_seq = 0"))).rejects.toThrow("forward");
    expect(await org.verifyAudit(ORG)).toMatchObject({ ok: true, rows: 0, head });
  });

  it("notices a row written around the chain", async () => {
    await sql((s) => s.exec(
      "INSERT INTO audit (seq, category, action, detail, actor, at, prev, hash) VALUES (2, 'security', 'x', '{}', NULL, 0, ?, ?)",
      GENESIS, auditHash(GENESIS, { seq: 2, category: "security", action: "x", detail: "{}", actor: null, at: 0 }),
    ));
    expect(await org.verifyAudit(ORG)).toMatchObject({ ok: false, brokenAt: 2 });
  });

  it("notices a forged hash", async () => {
    const head = (await org.verifyAudit(ORG)).head;
    await sql((s) => s.exec(
      "INSERT INTO audit (seq, category, action, detail, actor, at, prev, hash) VALUES (2, 'security', 'x', '{}', NULL, 0, ?, ?)",
      head, "f".repeat(64),
    ));
    expect(await org.verifyAudit(ORG)).toMatchObject({ ok: false, brokenAt: 2 });
  });
});
