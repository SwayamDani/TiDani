// Who may read which node, and at what level: the twin of
// server/src/services/access_policy.py's decide(), as a pure function. Pinned
// to decide.json in swarm_contracts/data/vectors; see the Python module for
// the rule and its rationale.

import { type Clearance, clearanceScore } from "@swarm/contracts";

export const ALLOWED = "allowed";
export const NOT_A_MEMBER = "not_a_member";
export const NOT_VISIBLE = "not_visible";
export const BELOW_FLOOR = "below_floor";

export type Reason = typeof ALLOWED | typeof NOT_A_MEMBER | typeof NOT_VISIBLE | typeof BELOW_FLOOR;

/** One person in one workspace, as far as access is concerned. */
export interface Principal {
  /** The workspace baseline (`user_roles.clearance`); null when not a member. */
  readonly baseline: Clearance | null;
  /**
   * Node name → the level reached through each team route that leads to it.
   * A Map, not an object: a node may be called "constructor".
   */
  readonly teamLevels: ReadonlyMap<string, readonly Clearance[]>;
}

export interface Node {
  readonly name: string;
  readonly scope: "company" | "team";
  readonly floor: Clearance;
}

export interface Decision {
  readonly allow: boolean;
  readonly level: Clearance | null;
  readonly reason: Reason;
}

function highest(levels: readonly Clearance[]): Clearance | null {
  let best: Clearance | null = null;
  for (const level of levels) {
    // Strictly greater, so the first of equal levels wins, as Python's max() does.
    if (best === null || clearanceScore(level) > clearanceScore(best)) best = level;
  }
  return best;
}

/** The level `principal` reads `node` at, or null if it is not visible to them. */
export function levelForNode(principal: Principal, node: Node): Clearance | null {
  if (principal.baseline === null) return null;
  if (node.scope === "company") return principal.baseline;
  return highest(principal.teamLevels.get(node.name) ?? []);
}

export function decide(principal: Principal, node: Node): Decision {
  if (principal.baseline === null) return { allow: false, level: null, reason: NOT_A_MEMBER };
  const level = levelForNode(principal, node);
  if (level === null) return { allow: false, level: null, reason: NOT_VISIBLE };
  if (clearanceScore(level) < clearanceScore(node.floor)) return { allow: false, level, reason: BELOW_FLOOR };
  return { allow: true, level, reason: ALLOWED };
}
