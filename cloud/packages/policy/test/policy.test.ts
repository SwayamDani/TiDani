// Pinned to decide.json and role_ladders.json, as server/tests/test_access_policy.py
// and server/tests/test_role_ladder_vectors.py pin the server.

import { parseClearance } from "@swarm/contracts";
import { vectors } from "@swarm/testing";
import { describe, expect, it } from "vitest";
import { canDeleteUser, decide, isTeamAdmin, isTeamManager, type Membership, type Node, type Workspace, type WorkspaceRole } from "../src/index.ts";

interface Decide {
  cases: {
    name: string;
    principal: { baseline: string | null; team_levels: Record<string, string[]> };
    node: { name: string; scope: Node["scope"]; floor: string };
    decision: { allow: boolean; level: string | null; reason: string };
  }[];
}
interface RawWorld {
  owner: string;
  roles: Record<string, WorkspaceRole>;
  teams: { id: string; parent: string | null }[];
  members: Membership[];
}
interface TeamCase { world: string; caller: string; team: string; allowed: boolean }
interface Ladders {
  worlds: Record<string, RawWorld>;
  team_admin: TeamCase[];
  team_manager: TeamCase[];
  can_delete_user: { world: string; caller: string; target: string; allowed: boolean }[];
}

const D = vectors("decide") as Decide;
const L = vectors("role_ladders") as Ladders;

function world(name: string): Workspace {
  const raw = L.worlds[name];
  if (raw === undefined) throw new Error(`no world ${name}`);
  return {
    owner: raw.owner,
    roles: new Map(Object.entries(raw.roles)),
    teams: new Map(raw.teams.map((t) => [t.id, t.parent])),
    members: raw.members,
  };
}

describe("decide", () => {
  it.each(D.cases)("$name", ({ principal, node, decision }) => {
    const got = decide(
      {
        baseline: principal.baseline === null ? null : parseClearance(principal.baseline),
        teamLevels: new Map(Object.entries(principal.team_levels).map(([n, levels]) => [n, levels.map(parseClearance)])),
      },
      { name: node.name, scope: node.scope, floor: parseClearance(node.floor) },
    );
    expect(got).toStrictEqual(decision);
  });
});

describe("role ladders", () => {
  it.each(L.team_admin)("team admin, $world: $caller → $team", (c) => {
    expect(isTeamAdmin(world(c.world), c.caller, c.team)).toBe(c.allowed);
  });

  it.each(L.team_manager)("team manager, $world: $caller → $team", (c) => {
    expect(isTeamManager(world(c.world), c.caller, c.team)).toBe(c.allowed);
  });

  it.each(L.can_delete_user)("can delete, $world: $caller → $target", (c) => {
    expect(canDeleteUser(world(c.world), c.caller, c.target)).toBe(c.allowed);
  });
});
