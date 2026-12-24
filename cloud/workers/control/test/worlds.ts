// Seeding an OrgDO with a world from resolve.json, as the server's test seeds Postgres.

import { runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import V from "../../../../shared/src/swarm_contracts/data/vectors/resolve.json";
import type { OrgDO } from "../src/org.ts";

export { V };

export type World = (typeof V.worlds)[keyof typeof V.worlds];

/** A fresh org holding `world`, and the id of every label in it. */
export async function seed(world: World, people: string[]): Promise<{ orgId: string; org: DurableObjectStub<OrgDO>; ids: Map<string, string> }> {
  const orgId = crypto.randomUUID();
  const ids = new Map<string, string>();
  const id = (label: string): string => {
    if (!ids.has(label)) ids.set(label, crypto.randomUUID());
    return ids.get(label) as string;
  };
  const org = env.ORG.getByName(`org:${orgId}`);
  await org.create(orgId, { name: "resolve", ownerUserId: id(world.owner) });
  for (const person of people) id(person);
  await runInDurableObject(org, (_instance: OrgDO, state) => {
    const sql = state.storage.sql;
    for (const [label, m] of Object.entries(world.members)) {
      sql.exec("INSERT INTO members (user_id, role, clearance, created_at) VALUES (?, ?, ?, 0)", id(label), m.role, m.clearance);
    }
    const paths = new Map<string, string>();
    for (const t of world.teams) {
      const path = t.parent === null ? id(t.id) : `${paths.get(t.parent) ?? ""}.${id(t.id)}`;
      paths.set(t.id, path);
      sql.exec(
        "INSERT INTO teams (id, name, parent_id, path, created_at) VALUES (?, ?, ?, ?, 0)",
        id(t.id), t.id, t.parent === null ? null : id(t.parent), path,
      );
    }
    for (const m of world.team_members) {
      sql.exec(
        "INSERT INTO team_members (team_id, user_id, role, clearance, added_at) VALUES (?, ?, ?, ?, 0)",
        id(m.team), id(m.user), m.role, m.clearance,
      );
    }
    for (const c of world.collaborations) {
      sql.exec(
        "INSERT INTO team_collaborations (team_id, shared_with_team_id, max_clearance, created_at, created_by) VALUES (?, ?, ?, 0, 'vectors')",
        id(c.team), id(c.shared_with), c.max_clearance,
      );
    }
    world.nodes.forEach((n, i) => {
      const nodeId = id(`node-${String(i)}`);
      sql.exec(
        "INSERT INTO nodes (id, name, owner_user_id, scope, floor, status, created_at) VALUES (?, ?, ?, ?, ?, 'active', 0)",
        nodeId, n.name, crypto.randomUUID(), n.scope, n.floor,
      );
      for (const team of n.teams) sql.exec("INSERT INTO team_nodes (team_id, node_id) VALUES (?, ?)", id(team), nodeId);
    });
  });
  return { orgId, org, ids };
}

