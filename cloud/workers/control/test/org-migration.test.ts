// The nodes table rebuild (org.ts, the step that drops UNIQUE (owner_user_id) and adds kind):
// a database in the old shape, with rows and the tables that point at them, comes through whole.

import { runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { describe, expect, it } from "vitest";
import type { OrgDO } from "../src/org.ts";
import { STEPS } from "../src/org.ts";
import { migrate } from "../src/schema.ts";

const KEY = "A".repeat(43);

describe("the nodes rebuild", () => {
  it("keeps every node, its teams, its presence and its triggers, and lets a person have several", async () => {
    const org = crypto.randomUUID();
    const stub = env.ORG.getByName(`org:${org}`);
    await stub.create(org, { name: "Acme", ownerUserId: crypto.randomUUID() });
    await runInDurableObject(stub, (_i: OrgDO, state) => {
      const sql = state.storage.sql;
      const last = STEPS.length - 2; // the rebuild is the step before the routing key's
      // Back to the old shape: the step before the rebuild's tables, as they were (and before the routing key's).
      sql.exec("DROP TABLE routing_keys; DROP TABLE server_enroll_keys; DROP TABLE team_nodes; DROP TABLE presence; DROP TABLE nodes");
      sql.exec(`CREATE TABLE nodes (
        id TEXT PRIMARY KEY, name TEXT, owner_user_id TEXT NOT NULL UNIQUE,
        scope TEXT NOT NULL DEFAULT 'company' CHECK (scope IN ('company', 'team')), floor TEXT NOT NULL DEFAULT 'A',
        status TEXT NOT NULL DEFAULT 'pending',
        device_public_key TEXT CHECK (device_public_key IS NULL OR (length(device_public_key) = 43 AND device_public_key NOT GLOB '*[^A-Za-z0-9_-]*')),
        description TEXT NOT NULL DEFAULT '', registered_at INTEGER, created_at INTEGER NOT NULL);
        CREATE UNIQUE INDEX nodes_name ON nodes (name) WHERE name IS NOT NULL;
        CREATE TABLE team_nodes (
          team_id TEXT NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
          node_id TEXT NOT NULL REFERENCES nodes (id) ON DELETE CASCADE, PRIMARY KEY (team_id, node_id));
        CREATE INDEX team_nodes_node ON team_nodes (node_id);
        CREATE TABLE presence (node_id TEXT PRIMARY KEY REFERENCES nodes (id) ON DELETE CASCADE, online INTEGER NOT NULL CHECK (online IN (0, 1)), at INTEGER NOT NULL);`);
      sql.exec("UPDATE schema_version SET version = ?", last);
      sql.exec("INSERT INTO teams (id, name, path, level, created_at) VALUES ('t1', 'Sales', 't1', 'A', 1), ('t2', 'Ops', 't2', 'A', 1)");
      sql.exec(`INSERT INTO nodes (id, name, owner_user_id, scope, floor, status, device_public_key, description, registered_at, created_at) VALUES
        ('n1', 'laptop', 'u1', 'team', 'C', 'active', '${KEY}', 'desk', 5, 1),
        ('n2', 'old', 'u2', 'company', 'A', 'active', NULL, '', NULL, 2),
        ('n3', NULL, 'u3', 'company', 'A', 'inactive', NULL, '', 3, 3)`);
      sql.exec("INSERT INTO team_nodes (team_id, node_id) VALUES ('t1', 'n1'), ('t2', 'n1'), ('t1', 'n2')");
      sql.exec("INSERT INTO presence (node_id, online, at) VALUES ('n1', 1, 9), ('n2', 0, 8)");
      sql.exec("DELETE FROM routing_dirty");

      migrate(sql, STEPS);

      expect(sql.exec<{ version: number }>("SELECT version FROM schema_version").one().version).toBe(STEPS.length);
      expect(sql.exec("SELECT id, name, owner_user_id, kind, scope, floor, status, device_public_key, description, registered_at, created_at FROM nodes ORDER BY id").toArray()).toEqual([
        { id: "n1", name: "laptop", owner_user_id: "u1", kind: "computer", scope: "team", floor: "C", status: "active", device_public_key: KEY, description: "desk", registered_at: 5, created_at: 1 },
        { id: "n2", name: "old", owner_user_id: "u2", kind: "computer", scope: "company", floor: "A", status: "active", device_public_key: null, description: "", registered_at: null, created_at: 2 },
        { id: "n3", name: null, owner_user_id: "u3", kind: "computer", scope: "company", floor: "A", status: "inactive", device_public_key: null, description: "", registered_at: 3, created_at: 3 },
      ]);
      expect(sql.exec("SELECT team_id, node_id FROM team_nodes ORDER BY team_id, node_id").toArray())
        .toEqual([{ team_id: "t1", node_id: "n1" }, { team_id: "t1", node_id: "n2" }, { team_id: "t2", node_id: "n1" }]);
      expect(sql.exec("SELECT node_id, online, at FROM presence ORDER BY node_id").toArray())
        .toEqual([{ node_id: "n1", online: 1, at: 9 }, { node_id: "n2", online: 0, at: 8 }]);
      expect(sql.exec("PRAGMA foreign_key_check").toArray()).toEqual([]);

      // Still tied: a node's rows cascade away with it, and the unique name stays.
      expect(() => sql.exec("INSERT INTO nodes (id, name, owner_user_id, created_at) VALUES ('x', 'laptop', 'u9', 1)")).toThrow();
      expect(() => sql.exec("INSERT INTO nodes (id, name, owner_user_id, kind, created_at) VALUES ('x', 'y', 'u9', 'robot', 1)")).toThrow();
      // The triggers came back with it.
      sql.exec("DELETE FROM routing_dirty");
      sql.exec("UPDATE nodes SET status = 'inactive' WHERE id = 'n2'");
      expect(sql.exec("SELECT 1 FROM routing_dirty").toArray()).toHaveLength(1);
      sql.exec("DELETE FROM nodes WHERE id = 'n1'");
      expect(sql.exec("SELECT 1 FROM team_nodes WHERE node_id = 'n1'").toArray()).toHaveLength(0);
      expect(sql.exec("SELECT 1 FROM presence WHERE node_id = 'n1'").toArray()).toHaveLength(0);

      // A person with two nodes, now allowed.
      sql.exec("INSERT INTO nodes (id, name, owner_user_id, created_at) VALUES ('a', 'a', 'u2', 1), ('b', 'b', 'u2', 1)");
      expect(sql.exec("SELECT count(*) AS n FROM nodes WHERE owner_user_id = 'u2'").one()["n"]).toBe(3);
    });
  });
});
