// Who reaches which node in one org, and at what level: server/src/services/access_policy.py
// resolve(), over OrgDO's tables (implementation plan P4.2). The rule itself is
// @swarm/policy's decide(); this gathers what it needs. Pinned, with the server, to
// resolve.json in swarm_contracts/data/vectors.
//
// The one difference from Postgres: team_nodes is keyed by node id, so the routes are
// gathered by id, and decide() is handed the id where Python hands it the name (it only
// uses it to look the routes up).

import { type Clearance, clearanceScore, parseClearance } from "@swarm/contracts";
import { BELOW_FLOOR, decide, type Principal } from "@swarm/policy";

export interface NodeGrant {
  readonly nodeId: string;
  readonly name: string;
  readonly scope: "company" | "team";
  readonly level: Clearance;
}

export interface Access {
  /** Every node the person may reach, online or not, by name. */
  readonly grants: readonly NodeGrant[];
  /** Nodes they can see but are below the floor of, by id. Invisible nodes are in neither. */
  readonly belowFloor: readonly string[];
}

const LOWEST = parseClearance("A");

/** A stored level. A malformed one reads as the lowest, never the highest. */
export function storedLevel(raw: string | null): Clearance {
  try {
    return parseClearance(raw === null || raw === "" ? "A" : raw);
  } catch {
    return LOWEST;
  }
}

function lower(a: Clearance, b: Clearance): Clearance {
  // Python's min(): the first of equal levels.
  return clearanceScore(b) < clearanceScore(a) ? b : a;
}

type NodeRow = { id: string; name: string; scope: string; floor: string };

/** `userId`'s access in the org whose tables `sql` holds; `ownerUserId` is the org's owner. */
export function resolveAccess(sql: SqlStorage, ownerUserId: string, userId: string): Access {
  const member = sql.exec<{ clearance: string }>("SELECT clearance FROM members WHERE user_id = ?", userId).toArray()[0];
  if (member === undefined && userId !== ownerUserId) return { grants: [], belowFloor: [] };

  const own = new Map<string, Clearance>();
  for (const r of sql.exec<{ team_id: string; clearance: string }>("SELECT team_id, clearance FROM team_members WHERE user_id = ?", userId)) {
    own.set(r.team_id, storedLevel(r.clearance));
  }

  // team id → the levels this person reaches that team's nodes at, one per route.
  const routes = new Map<string, Clearance[]>();
  const route = (team: string, level: Clearance) => {
    const levels = routes.get(team);
    if (levels === undefined) routes.set(team, [level]);
    else levels.push(level);
  };
  for (const [team, level] of own) {
    route(team, level);
    const path = sql.exec<{ path: string }>("SELECT path FROM teams WHERE id = ?", team).toArray()[0]?.path;
    if (path === undefined) continue;
    // The subtree, by the path's range on its unique index ('/' follows '.').
    for (const d of sql.exec<{ id: string }>("SELECT id FROM teams WHERE path > ? AND path < ?", `${path}.`, `${path}/`)) {
      route(d.id, level);
    }
  }
  if (own.size > 0) {
    const shared = sql.exec<{ team_id: string; shared_with_team_id: string; max_clearance: string }>(
      "SELECT team_id, shared_with_team_id, max_clearance FROM team_collaborations WHERE shared_with_team_id IN (SELECT value FROM json_each(?))",
      JSON.stringify([...own.keys()]),
    );
    for (const r of shared) {
      const mine = own.get(r.shared_with_team_id);
      if (mine !== undefined) route(r.team_id, lower(mine, storedLevel(r.max_clearance)));
    }
  }

  // node id → levels through each team it is assigned to.
  const teamLevels = new Map<string, Clearance[]>();
  if (routes.size > 0) {
    const assigned = sql.exec<{ team_id: string; node_id: string }>(
      "SELECT team_id, node_id FROM team_nodes WHERE team_id IN (SELECT value FROM json_each(?))",
      JSON.stringify([...routes.keys()]),
    );
    for (const r of assigned) {
      const levels = teamLevels.get(r.node_id) ?? [];
      levels.push(...(routes.get(r.team_id) ?? []));
      teamLevels.set(r.node_id, levels);
    }
  }

  const principal: Principal = { baseline: storedLevel(member?.clearance ?? null), teamLevels };
  const grants: NodeGrant[] = [];
  const belowFloor: string[] = [];
  // A node never named is never reached, as in Postgres (load_nodes).
  for (const n of sql.exec<NodeRow>("SELECT id, name, scope, floor FROM nodes WHERE name IS NOT NULL ORDER BY name")) {
    const scope = n.scope === "team" ? "team" : "company";
    const decision = decide(principal, { name: n.id, scope, floor: storedLevel(n.floor) });
    if (decision.allow && decision.level !== null) grants.push({ nodeId: n.id, name: n.name, scope, level: decision.level });
    else if (decision.reason === BELOW_FLOOR) belowFloor.push(n.id);
  }
  return { grants, belowFloor };
}
