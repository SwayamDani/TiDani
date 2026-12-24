// What the People screen derives from the cloud's lists: team names per person, level choices, labels.

import { clearanceLevels, clearanceScore, type Me, type TeamNode, type TeamRole, type WorkspaceRole } from "@tidani/api";
import type { SelectOption } from "@tidani/ui";

export const peopleKeys = {
  people: ["workspace", "people"] as const,
  removed: ["workspace", "people", "removed"] as const,
  tree: ["workspace", "teams", "tree"] as const,
  team: (id: string) => ["workspace", "teams", id] as const,
  computers: ["workspace", "teams", "computers"] as const,
};

/** What to call someone: their name, else the part of their email before the @. */
export function displayName(who: { name?: string | null; email: string }): string {
  const name = who.name?.trim() ?? "";
  return name !== "" ? name : who.email.split("@")[0] || who.email;
}

export const ROLE_LABEL: Record<WorkspaceRole, string> = { admin: "Admin", user: "Member" };
export const roleOptions: SelectOption[] = [
  { value: "user", label: "Member" },
  { value: "admin", label: "Admin" },
];

export const TEAM_ROLE_LABEL: Record<TeamRole, string> = { member: "Member", lead: "Lead", manager: "Manager", admin: "Team admin" };
export const teamRoleOptions: SelectOption[] = (["member", "lead", "manager", "admin"] as const).map((value) => ({ value, label: TEAM_ROLE_LABEL[value] }));

/** The levels you may hand out: up to your own, because the cloud refuses a level above it. Keeps `current` so it can show. */
export function levelOptions(me: Me, current?: string): SelectOption[] {
  const tiers = clearanceLevels(me.clearance).filter((l) => l.length === 1);
  const all = current !== undefined && current !== "" && !tiers.includes(current) ? [...tiers, current] : tiers;
  return all.sort((a, b) => clearanceScore(a) - clearanceScore(b)).map((value) => ({ value, label: `Level ${value}` }));
}

export interface FlatTeam {
  readonly id: string;
  readonly name: string;
  readonly depth: number;
}

export function flatten(tree: readonly TeamNode[], depth = 0): FlatTeam[] {
  return tree.flatMap((t) => [{ id: t.id, name: t.name, depth }, ...flatten(t.children, depth + 1)]);
}

/** Every team a person is in, by name, from the tree. */
export function teamsByEmail(tree: readonly TeamNode[]): Map<string, string[]> {
  const out = new Map<string, string[]>();
  const walk = (nodes: readonly TeamNode[]) => {
    for (const t of nodes) {
      for (const m of t.members) out.set(m.email, [...(out.get(m.email) ?? []), t.name]);
      walk(t.children);
    }
  };
  walk(tree);
  return out;
}

export function findTeam(tree: readonly TeamNode[], id: string): TeamNode | undefined {
  for (const t of tree) {
    if (t.id === id) return t;
    const inner = findTeam(t.children, id);
    if (inner !== undefined) return inner;
  }
  return undefined;
}
