// The role ladders, as pure functions of a workspace: the twins of
// server/src/routers/relay.py's _require_team_admin and _require_team_manager
// and server/src/services/teams.py's can_delete_user. Pinned to
// role_ladders.json in swarm_contracts/data/vectors.
//
// Workspace roles: owner > workspace admin ("admin") > everyone else ("user").
// Team roles: member < lead (cosmetic) < manager < admin. A team admin
// controls their team's whole branch; a manager only their exact team.

export type WorkspaceRole = "admin" | "user";
export type TeamRole = "member" | "lead" | "manager" | "admin";

export interface Membership {
  readonly team: string;
  readonly user: string;
  readonly role: TeamRole;
}

/** What the ladders read about one workspace. Anyone not in `roles` and not the owner is not a member. */
export interface Workspace {
  readonly owner: string;
  readonly roles: ReadonlyMap<string, WorkspaceRole>;
  /** Team id → parent team id, null at the top. */
  readonly teams: ReadonlyMap<string, string | null>;
  readonly members: readonly Membership[];
}

/** `team` and every team above it, or nothing for a team the workspace doesn't have. */
function ancestors(ws: Workspace, team: string): Set<string> {
  const out = new Set<string>();
  let at: string | null | undefined = team;
  while (at !== null && at !== undefined && ws.teams.has(at) && !out.has(at)) {
    out.add(at);
    at = ws.teams.get(at);
  }
  return out;
}

/** The teams strictly beneath `team`. */
function strictDescendants(ws: Workspace, team: string): Set<string> {
  const out = new Set<string>();
  for (const id of ws.teams.keys()) {
    if (id !== team && ancestors(ws, id).has(team)) out.add(id);
  }
  return out;
}

function teamsWhere(ws: Workspace, user: string, role?: TeamRole): Set<string> {
  return new Set(
    ws.members.filter((m) => m.user === user && ws.teams.has(m.team) && (role === undefined || m.role === role))
      .map((m) => m.team),
  );
}

function isWorkspaceAdmin(ws: Workspace, user: string): boolean {
  return user === ws.owner || ws.roles.get(user) === "admin";
}

/** The owner, a workspace admin, or a team admin of `team` or any team above it. */
export function isTeamAdmin(ws: Workspace, caller: string, team: string): boolean {
  if (isWorkspaceAdmin(ws, caller)) return true;
  const above = ancestors(ws, team);
  return ws.members.some((m) => m.user === caller && m.role === "admin" && above.has(m.team));
}

/** {@link isTeamAdmin}, or a manager of exactly `team`: manager authority does not inherit down. */
export function isTeamManager(ws: Workspace, caller: string, team: string): boolean {
  return isTeamAdmin(ws, caller, team)
    || ws.members.some((m) => m.user === caller && m.role === "manager" && m.team === team);
}

/** owner 4 > workspace admin 3 > team admin 2 > everyone else 0. */
export function workspaceRank(ws: Workspace, user: string): 0 | 2 | 3 | 4 {
  if (user === ws.owner) return 4;
  if (ws.roles.get(user) === "admin") return 3;
  if (teamsWhere(ws, user, "admin").size > 0) return 2;
  return 0;
}

/**
 * Whether `caller` outranks `target` enough to delete their account. Never the
 * owner, never yourself. A workspace admin (or the owner) reaches anyone ranked
 * below them; a team admin only people whose teams all lie inside their branch,
 * and another team admin only if each team that admin runs is strictly beneath
 * one the caller runs.
 */
export function canDeleteUser(ws: Workspace, caller: string, target: string): boolean {
  if (caller === target) return false;
  const callerRank = workspaceRank(ws, caller);
  const targetRank = workspaceRank(ws, target);
  if (targetRank >= 4) return false;
  if (callerRank < 2) return false;
  if (callerRank >= 3) return callerRank > targetRank;

  if (targetRank >= 3) return false;
  const callerAdminTeams = teamsWhere(ws, caller, "admin");
  const strictlyBelow = new Set([...callerAdminTeams].flatMap((t) => [...strictDescendants(ws, t)]));
  const branch = new Set([...callerAdminTeams, ...strictlyBelow]);
  const targetTeams = teamsWhere(ws, target);
  if (targetTeams.size === 0 || ![...targetTeams].every((t) => branch.has(t))) return false;
  if (targetRank === 2) return [...teamsWhere(ws, target, "admin")].every((t) => strictlyBelow.has(t));
  return true;
}
