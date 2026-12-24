// The admin API for an org on OrgDO (implementation plan P4.8): positions, creating and
// deleting teams, collaborations, and a node's access, removal and restart. Ported from
// server/src/routers/{positions,relay,classification}.py with their checks, their order and
// their messages, so a client can't tell which side answered. Pinned with the server by
// admin_api.json.
//
// From P7 also the endpoints that read or return someone else's email (team members, user
// lists, a team's detail, the tree), which waited for accounts: OrgDO keeps each member's
// email sealed under this org's own DEK (`people`, members.email), so a list of members is
// one object's work, never a call per person. The caller's own email comes from their
// verified token, for the audit rows that name them.

import { parseClearance, type RoutingMode } from "@swarm/contracts";
import { canDeleteUser, isTeamAdmin, isTeamManager, type Workspace, workspaceRank, type WorkspaceRole } from "@swarm/policy";
import { resolveAccess } from "../access.ts";
import { type LimitKind, PLAN_LIMIT_CODE, planLimitDetail } from "../accounts/plan-limits.ts";
import type { Mail } from "../mail.ts";
import type { RulesOp } from "../node.ts";
import { breakdown, byTeam, clearRollups, dailyCounts, recentEvents, sinceHour, summaryCounts } from "../rollups.ts";
import { EntryError, normaliseEntry } from "./entries.ts";
import { allocateBetween, LadderExhaustedError, lenientScore, pyRepr } from "./ladder.ts";

export interface Caller {
  readonly userId: string;
  readonly email: string;
}

export type AdminRequest =
  | { readonly op: "positions.list" }
  | { readonly op: "positions.create"; readonly body: Record<string, unknown> }
  | { readonly op: "positions.update"; readonly id: string; readonly body: Record<string, unknown> }
  | { readonly op: "positions.delete"; readonly id: string }
  | { readonly op: "teams.create"; readonly body: Record<string, unknown> }
  | { readonly op: "teams.delete"; readonly teamId: string }
  | { readonly op: "collaborations.add"; readonly teamId: string; readonly body: Record<string, unknown> }
  | { readonly op: "collaborations.remove"; readonly teamId: string; readonly sharedWith: string }
  | { readonly op: "nodes.access"; readonly node: string; readonly body: Record<string, unknown> }
  | { readonly op: "nodes.remove"; readonly node: string }
  | { readonly op: "nodes.restart"; readonly node: string }
  | { readonly op: "classifications.list"; readonly node: string }
  | { readonly op: "classifications.replace"; readonly node: string; readonly entries: readonly Record<string, unknown>[]; readonly expectedVersion: number }
  | { readonly op: "classifications.apply"; readonly node: string }
  | { readonly op: "classifications.upsert"; readonly node: string; readonly body: Record<string, unknown> }
  | { readonly op: "classifications.history"; readonly node: string; readonly path: string | null; readonly limit: number }
  | { readonly op: "metrics.breakdown"; readonly range: string | null }
  | { readonly op: "metrics.byTeam"; readonly range: string | null }
  | { readonly op: "metrics.daily"; readonly range: string }
  | { readonly op: "metrics.clear" }
  // P7: the endpoints that read or write someone's email.
  | { readonly op: "users.list" }
  | { readonly op: "users.clearance"; readonly body: Record<string, unknown> }
  | { readonly op: "users.tag"; readonly email: string; readonly body: Record<string, unknown> }
  | { readonly op: "users.teams"; readonly email: string }
  | { readonly op: "users.pendingDeletions" }
  | { readonly op: "teams.list" }
  | { readonly op: "teams.tree" }
  | { readonly op: "teams.get"; readonly teamId: string }
  | { readonly op: "teams.rename"; readonly teamId: string; readonly body: Record<string, unknown> }
  | { readonly op: "members.add"; readonly teamId: string; readonly body: Record<string, unknown> }
  | { readonly op: "members.remove"; readonly teamId: string; readonly email: string }
  | { readonly op: "members.update"; readonly teamId: string; readonly email: string; readonly body: Record<string, unknown> }
  | { readonly op: "teams.assignNode"; readonly teamId: string; readonly body: Record<string, unknown> }
  | { readonly op: "teams.unassignNode"; readonly teamId: string; readonly node: string }
  | { readonly op: "company" }
  | { readonly op: "nodes.list" }
  | { readonly op: "nodes.describe"; readonly node: string; readonly body: Record<string, unknown> }
  | { readonly op: "nodes.summary"; readonly node: string }
  | { readonly op: "routing.get" }
  | { readonly op: "routing.set"; readonly body: Record<string, unknown> }
  | { readonly op: "metrics.summary"; readonly range: string | null }
  | { readonly op: "logs"; readonly category: string; readonly search: string | null; readonly limit: number }
  | { readonly op: "users.clearanceMap"; readonly email: string };

export interface AdminResult {
  readonly status: number;
  readonly body: unknown;
}

/** What the admin API needs of its OrgDO. */
export interface AdminContext {
  readonly sql: SqlStorage;
  readonly orgId: string;
  readonly ownerId: string;
  readonly issuer: string;
  /** Run `fn` as one transaction. */
  transaction<T>(fn: () => T): T;
  audit(category: "security" | "query" | "system", action: string, detail: string, actor: string | null): void;
  /** An outbox effect, inside the current transaction. */
  effect(target: string, kind: string, payload: Record<string, unknown>): void;
  bumpEpoch(): number;
  /** A frame for a node now, if it is connected: whether it went. */
  command(nodeId: string, frame: Record<string, unknown>): Promise<boolean>;
  /** How many of the node's rules are at `level`. */
  rulesAt(nodeId: string, level: string): Promise<number>;
  /** One operation on the node's rules, its answer as JSON text. */
  rules(nodeId: string, op: RulesOp): Promise<string>;
  /** The node's latest file counts, or null if it sent none. */
  nodeStats(nodeId: string): Promise<{ bands: readonly { hi: string; files: Readonly<Record<string, number>> }[] } | null>;
  /** How routing is doing, from the router. */
  routingStatus(): Promise<{ mode: string; live: boolean; profiled: number; sessions: number; cited: number; kept: number; warmth: number; auditShare: number }>;
  /** The org's routing setting, which the router is told. */
  setRoutingMode(mode: RoutingMode): void;
  /** The org's name (orchestrators.name). */
  readonly orgName: string;
  /** How long a deleted account is kept (ACCOUNT_DELETION_GRACE_DAYS), in ms. */
  readonly graceMs: number;
  /** A member's email sealed at members.email, and opened again. */
  sealEmail(userId: string, email: string): Promise<string>;
  openEmail(userId: string, sealed: string): Promise<string>;
  /** An invite's token sealed at invites.token (bound to its row, the token's hash), and opened again. */
  sealInvite(tokenHash: string, userId: string, token: string): Promise<string>;
  openInvite(tokenHash: string, userId: string, sealed: string): Promise<string>;
  /** A member's name sealed at members.name, and opened again. */
  sealName(userId: string, name: string): Promise<string>;
  openName(userId: string, sealed: string): Promise<string>;
  /** The directory's blind index of an email (EMAIL_INDEX_KEY), which `people` is searched by. */
  emailIndex(email: string): Promise<string>;
  /** Queue an email; never throws. */
  mail(mail: Mail): Promise<void>;
}

export class Refused extends Error {
  constructor(readonly status: number, readonly detail: string, readonly code?: string) {
    super(detail);
  }

  /** The answer's body: {detail}, with its machine code when it has one. */
  body(): { detail: string; code?: string } {
    return this.code === undefined ? { detail: this.detail } : { detail: this.detail, code: this.code };
  }
}

/** A plan's limit reached: 409 {detail, code: "plan_limit"}. */
function planLimit(kind: LimitKind, n: number): Refused {
  return new Refused(409, planLimitDetail(kind, n), PLAN_LIMIT_CODE);
}

const ok = (body: unknown): AdminResult => ({ status: 200, body });

// Seeded into a workspace with no positions (server/src/services/positions.py DEFAULT_POSITIONS).
const DEFAULT_POSITIONS: readonly [string, string, string][] = [
  ["Employee", "A", "Standard access to company-wide material"],
  ["Senior", "C", "Experienced individual contributor"],
  ["Lead", "F", "Leads a team or project"],
  ["Manager", "J", "Manages people or a function"],
  ["Director", "N", "Owns a department"],
  ["Executive", "S", "Company officer"],
  ["Owner", "ZZ", "Workspace owner — full access"],
];

type MemberRow = { role: string; clearance: string };
type PersonRow = { user_id: string; email_enc: string; activated: number; deleted_at: number | null; deleted_by_user_id: string | null; deleted_with_org: number };
type TeamRow = { id: string; name: string; description: string; parent_id: string | null; level: string | null };

/** The team roles, in ascending order (relay.TEAM_MEMBER_ROLES), and their Python repr for messages. */
const TEAM_MEMBER_ROLES = ["member", "lead", "manager", "admin"] as const;
const TEAM_ROLES_REPR = "('member', 'lead', 'manager', 'admin')";

/** `(body.get(k) or "").strip().lower() or None`: the email a workspace-users body names, or null. */
export function bodyEmail(body: Record<string, unknown>): string | null {
  const v = body["email"];
  if (typeof v !== "string") return null;
  return strip(v).toLowerCase() || null;
}

const iso = (ms: number): string => new Date(ms).toISOString();
type NodeRow = { id: string; name: string; owner_user_id: string; kind: string; scope: string; floor: string; description: string };

/** The owner id of a workspace-owned node (a server): no account has it, so no person owns it. */
export const SERVER_OWNER_PREFIX = "server:";
/** How long a server enrollment key lives. */
export const ENROLL_KEY_TTL_MS = 24 * 3600 * 1000;

/** The plan's limits on nodes (null: none), as OrgDO checks them in the transaction that writes. */
export interface NodeLimits {
  readonly computers: number | null;
  readonly perPerson: number | null;
  readonly servers: number | null;
}

/** What a registration or enrollment answers with, before the worker adds the workspace's issuer. */
export interface Registered {
  nodeId: string; nodeName: string; role: string; clearance: string; floor: string; scope: string; deviceKey: boolean; keyChanged: boolean;
}
type PositionRow = { id: string; name: string; level: string; description: string; is_default: number };

/** Python's str() of a JSON value, as an f-string writes it. */
function pyStr(v: unknown): string {
  if (v === undefined || v === null) return "None";
  if (typeof v === "string") return v;
  if (typeof v === "boolean") return v ? "True" : "False";
  if (typeof v === "number") return String(v);
  return JSON.stringify(v);
}

/** Python's str.strip(): its whitespace, which is wider than JavaScript's trim() only in corners. */
const strip = (s: string): string => s.trim();
const MAX_NODE_DESCRIPTION = 500;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
/**
 * A person in an audit line. The audit trail holds ids, never addresses, so it can sit in the
 * write-once archive wherever that is: the address is looked up when an admin reads the line.
 */
const USER_TOKEN = /\{user:([0-9a-f-]{36})\}/g;
const userToken = (userId: string): string => `{user:${userId}}`;
/** A person by id, or if the address is nobody here, that nothing of them is kept. */
const named = (p: { user_id: string } | undefined): string => (p === undefined ? "someone not in this workspace" : userToken(p.user_id));
/** `body.get(key) or default`: a falsy value (absent, null, "", 0, false) is the default. */
function orDefault(body: Record<string, unknown>, key: string, fallback: string): unknown {
  const v = body[key];
  return v === undefined || v === null || v === "" || v === 0 || v === false ? fallback : v;
}

export class OrgAdmin {
  constructor(private readonly ctx: AdminContext, private readonly caller: Caller) {}

  async run(request: AdminRequest): Promise<AdminResult> {
    try {
      switch (request.op) {
        case "positions.list": return this.positionsList();
        case "positions.create": return this.positionsCreate(request.body);
        case "positions.update": return this.positionsUpdate(request.id, request.body);
        case "positions.delete": return await this.positionsDelete(request.id);
        case "teams.create": return this.teamsCreate(request.body);
        case "teams.delete": return this.teamsDelete(request.teamId);
        case "collaborations.add": return this.collaborationAdd(request.teamId, request.body);
        case "collaborations.remove": return this.collaborationRemove(request.teamId, request.sharedWith);
        case "nodes.access": return this.nodeAccess(request.node, request.body);
        case "nodes.remove": return await this.nodeRemove(request.node);
        case "nodes.restart": return await this.nodeRestart(request.node);
        case "classifications.list": return await this.rulesOf(request.node, { op: "list" });
        case "classifications.history": {
          // The router's own wrapping (routers/classification.py classification_history).
          const result = await this.rulesOf(request.node, { op: "history", path: request.path, limit: request.limit });
          return result.status === 200 ? ok({ history: result.body }) : result;
        }
        case "classifications.replace": return await this.rulesReplace(request.node, request.entries, request.expectedVersion);
        case "classifications.upsert": return await this.rulesUpsert(request.node, request.body);
        case "classifications.apply": return await this.rulesApply(request.node);
        // P5.5: from the hourly rollups; relay._admin_workspace guards all three.
        case "metrics.breakdown":
          this.requireWorkspace();
          this.requireWorkspaceAdmin();
          return ok(breakdown(this.sql, sinceHour(request.range)));
        case "metrics.byTeam":
          this.requireWorkspace();
          this.requireWorkspaceAdmin();
          return ok(byTeam(this.sql, sinceHour(request.range)));
        case "metrics.daily":
          this.requireWorkspace();
          this.requireWorkspaceAdmin();
          return ok(dailyCounts(this.sql, request.range));
        case "metrics.clear": {
          this.requireWorkspace();
          this.requireWorkspaceAdmin();
          const deleted = this.ctx.transaction(() => clearRollups(this.sql));
          return ok({ cleared: true, deleted });
        }
        case "users.list": return await this.usersList();
        case "users.clearance": return await this.usersClearance(request.body);
        case "users.tag": return await this.usersTag(request.email, request.body);
        case "users.teams": return await this.usersTeams(request.email);
        case "users.pendingDeletions": return await this.pendingDeletions();
        case "teams.list": return await this.teamsList();
        case "teams.tree": return await this.teamsTree();
        case "teams.get": return await this.teamGet(request.teamId);
        case "teams.rename": return await this.teamRename(request.teamId, request.body);
        case "members.add": return await this.memberAdd(request.teamId, request.body);
        case "members.remove": return await this.memberRemove(request.teamId, request.email);
        case "members.update": return await this.memberUpdate(request.teamId, request.email, request.body);
        case "teams.assignNode": return await this.nodeAssign(request.teamId, request.body);
        case "teams.unassignNode": return await this.nodeUnassign(request.teamId, request.node);
        case "company": return ok({ name: this.ctx.orgName || "Company" });
        case "nodes.list": return await this.nodesList();
        case "nodes.describe": return this.nodeDescribe(request.node, request.body);
        case "nodes.summary": return await this.nodeSummary(request.node);
        case "routing.get": return await this.routingGet();
        case "routing.set": return await this.routingSet(request.body);
        case "metrics.summary":
          this.requireWorkspace();
          this.requireWorkspaceAdmin();
          return ok(await this.summary(request.range));
        case "logs": return await this.logs(request.category, request.search, request.limit);
        case "users.clearanceMap": return await this.clearanceMap(request.email);
      }
    } catch (err) {
      if (err instanceof Refused) return { status: err.status, body: err.body() };
      throw err;
    }
  }

  // --- Who the caller is ------------------------------------------------------------------

  private get sql(): SqlStorage {
    return this.ctx.sql;
  }

  private member(): MemberRow | undefined {
    return this.sql.exec<MemberRow>("SELECT role, clearance FROM members WHERE user_id = ?", this.caller.userId).toArray()[0];
  }

  /** tenancy.workspace_of: the caller owns this org or holds a role in it. */
  private inWorkspace(): boolean {
    return this.caller.userId === this.ctx.ownerId || this.member() !== undefined;
  }

  private requireWorkspace(): void {
    if (!this.inWorkspace()) throw new Refused(404, "No workspace for this account");
  }

  /** relay._require_workspace_admin: the owner, or user_roles.role = 'admin'. */
  private requireWorkspaceAdmin(): void {
    if (this.caller.userId === this.ctx.ownerId || this.member()?.role === "admin") return;
    throw new Refused(403, "Admin role required");
  }

  /** positions._require_admin and classification._require_admin_for_node: the role only, owner or not. */
  private requireAdminRole(): void {
    if (this.member()?.role !== "admin") throw new Refused(403, "Admin role required");
  }

  private workspace(): Workspace {
    const roles = new Map<string, WorkspaceRole>();
    for (const r of this.sql.exec<{ user_id: string; role: string }>("SELECT user_id, role FROM members")) {
      roles.set(r.user_id, r.role === "admin" ? "admin" : "user");
    }
    const teams = new Map<string, string | null>();
    for (const t of this.sql.exec<{ id: string; parent_id: string | null }>("SELECT id, parent_id FROM teams")) teams.set(t.id, t.parent_id);
    const members = this.sql.exec<{ team_id: string; user_id: string; role: string }>("SELECT team_id, user_id, role FROM team_members")
      .toArray().map((m) => ({ team: m.team_id, user: m.user_id, role: m.role as "member" | "lead" | "manager" | "admin" }));
    return { owner: this.ctx.ownerId, roles, teams, members };
  }

  private requireTeamAdmin(team: string): void {
    if (!isTeamAdmin(this.workspace(), this.caller.userId, team)) throw new Refused(403, "Admin or team-admin role required");
  }

  /** relay._require_team_manager: a team admin of it or above, or a manager of exactly it. */
  private requireTeamManager(team: string): void {
    if (!isTeamManager(this.workspace(), this.caller.userId, team)) {
      throw new Refused(403, "Admin, team-admin, or team-manager role required");
    }
  }

  /** relay._enforce_grant_cap: nobody grants above their own position; the owner is exempt. */
  private grantCap(clearance: string): void {
    if (this.caller.userId === this.ctx.ownerId) return;
    if (lenientScore(clearance) > this.ceiling()) {
      throw new Refused(403, `You cannot grant ${this.positionLabel(clearance)} — it is above your own position`);
    }
  }

  /** positions.caller_max_level: the caller's own clearance in user_roles, or A. */
  private ceiling(): number {
    return lenientScore(this.member()?.clearance || "A");
  }

  private positionLabel(level: string): string {
    return this.sql.exec<{ name: string }>("SELECT name FROM positions WHERE level = ?", level).toArray()[0]?.name ?? level;
  }

  private node(name: string): NodeRow {
    const row = this.findNode(name);
    if (row === undefined) throw new Refused(404, "Node not found in this workspace");
    return row;
  }

  private findNode(name: string): NodeRow | undefined {
    return this.sql.exec<NodeRow>("SELECT id, name, owner_user_id, kind, scope, floor, description FROM nodes WHERE name = ?", name).toArray()[0];
  }

  // --- Positions (routers/positions.py) ---------------------------------------------------

  private seedDefaults(): void {
    if (this.sql.exec("SELECT 1 FROM positions LIMIT 1").toArray().length > 0) return;
    const now = Date.now();
    for (const [name, level, description] of DEFAULT_POSITIONS) {
      this.sql.exec(
        "INSERT OR IGNORE INTO positions (id, name, level, description, is_default, created_at) VALUES (?, ?, ?, ?, 1, ?)",
        crypto.randomUUID(), name, level, description, now,
      );
    }
  }

  private positionsList(): AdminResult {
    if (this.member() === undefined) throw new Refused(403, "Not a member of any workspace");
    this.ctx.transaction(() => {
      this.seedDefaults();
    });
    const own = this.ceiling();
    const items = this.sql.exec<PositionRow>("SELECT id, name, level, description, is_default FROM positions").toArray()
      .sort((a, b) => lenientScore(a.level) - lenientScore(b.level))
      .map((p, rank) => {
        const score = lenientScore(p.level);
        return { id: p.id, name: p.name, level: p.level, description: p.description, is_default: p.is_default === 1, rank, score, grantable: score <= own };
      });
    return ok({ positions: items, max_grantable_level: this.member()?.clearance || "A", max_grantable_score: own });
  }

  private positionsCreate(body: Record<string, unknown>): AdminResult {
    this.requireAdminRole();
    const text = (k: string): string | null => {
      const v = body[k];
      return typeof v === "string" ? v : null;
    };
    const name = strip(text("name") ?? "");
    const description = text("description") ?? "";
    const above = text("above");
    const below = text("below");
    let level = text("level");
    return this.ctx.transaction(() => {
      this.seedDefaults();
      if (!name) throw new Refused(400, "Position name is required");
      const levelOf = (n: string) => this.sql.exec<{ level: string }>("SELECT level FROM positions WHERE name = ?", n).toArray()[0]?.level ?? null;
      if (level === null) {
        const lower = above ? levelOf(above) : null;
        const upper = below ? levelOf(below) : null;
        if (above && lower === null) throw new Refused(400, `No position named ${pyRepr(above)}`);
        if (below && upper === null) throw new Refused(400, `No position named ${pyRepr(below)}`);
        try {
          level = allocateBetween(lower, upper);
        } catch (err) {
          if (err instanceof LadderExhaustedError) throw new Refused(409, err.message);
          throw err;
        }
      } else {
        level = strip(level).toUpperCase();
        if (level.length < 1 || level.length > 2 || !/^\p{L}+$/u.test(level)) throw new Refused(400, `Invalid clearance level: ${pyRepr(level)}`);
      }
      const clash = this.sql.exec<{ name: string }>("SELECT name FROM positions WHERE name = ? OR level = ?", name, level).toArray()[0];
      if (clash !== undefined) throw new Refused(400, `A position named ${pyRepr(clash.name)} already occupies that name or level`);
      const score = lenientScore(level);
      // Creating a position above your own would let you classify what you cannot read.
      if (score > this.ceiling()) throw new Refused(403, "You cannot create a position ranked above your own");
      const id = crypto.randomUUID();
      this.sql.exec(
        "INSERT INTO positions (id, name, level, description, is_default, created_at) VALUES (?, ?, ?, ?, 0, ?)",
        id, name, level, strip(description), Date.now(),
      );
      return ok({ id, name, level, description: strip(description), is_default: false, score });
    });
  }

  private positionsUpdate(id: string, body: Record<string, unknown>): AdminResult {
    this.requireAdminRole();
    const name = strip(typeof body["name"] === "string" ? body["name"] : "");
    if (!name) throw new Refused(400, "Position name is required");
    const description = typeof body["description"] === "string" ? strip(body["description"]) : null;
    const clash = this.sql.exec<{ name: string }>("SELECT name FROM positions WHERE name = ? AND id <> ?", name, id).toArray()[0];
    if (clash !== undefined) throw new Refused(400, `A position named ${pyRepr(clash.name)} already occupies that name or level`);
    this.ctx.transaction(() => {
      if (description === null) this.sql.exec("UPDATE positions SET name = ? WHERE id = ?", name, id);
      else this.sql.exec("UPDATE positions SET name = ?, description = ? WHERE id = ?", name, description, id);
    });
    return ok({ ok: true });
  }

  private async positionsDelete(id: string): Promise<AdminResult> {
    this.requireAdminRole();
    const row = this.sql.exec<{ name: string; level: string }>("SELECT name, level FROM positions WHERE id = ?", id).toArray()[0];
    if (row === undefined) throw new Refused(400, "Position not found");
    // Rules live in the nodes' objects: ask each, then count the rest here.
    let files = 0;
    for (const n of this.sql.exec<{ id: string }>("SELECT id FROM nodes").toArray()) files += await this.ctx.rulesAt(n.id, row.level);
    return this.ctx.transaction(() => {
      const users = this.sql.exec<{ n: number }>("SELECT count(*) AS n FROM members WHERE clearance = ?", row.level).one().n;
      const members = this.sql.exec<{ n: number }>("SELECT count(*) AS n FROM team_members WHERE clearance = ?", row.level).one().n;
      const inUse = users + members + files;
      if (inUse > 0) {
        throw new Refused(400, `${pyRepr(row.name)} is still assigned to ${String(inUse)} user(s), team member(s), or classified file(s). Reassign them first.`);
      }
      this.sql.exec("DELETE FROM positions WHERE id = ?", id);
      return ok({ ok: true });
    });
  }

  // --- Teams (routers/relay.py, services/teams.py) ----------------------------------------

  private teamLevel(parent: string | null): string {
    let ceiling: string | null = null;
    let siblings: string[];
    if (parent === null) {
      siblings = this.sql.exec<{ level: string }>("SELECT level FROM teams WHERE parent_id IS NULL AND level IS NOT NULL").toArray().map((r) => r.level);
    } else {
      const p = this.sql.exec<{ level: string | null }>("SELECT level FROM teams WHERE id = ?", parent).toArray()[0];
      if (p === undefined || !p.level) throw new Refused(422, `Parent team ${pyRepr(parent)} has no allocated level`);
      ceiling = p.level;
      siblings = this.sql.exec<{ level: string }>("SELECT level FROM teams WHERE parent_id = ? AND level IS NOT NULL", parent).toArray().map((r) => r.level);
    }
    // The lowest existing sibling, or the ceiling: new teams stack downward.
    const lowest = siblings.length > 0 ? siblings.reduce((a, b) => (lenientScore(b) < lenientScore(a) ? b : a)) : null;
    try {
      return allocateBetween(null, lowest ?? ceiling);
    } catch (err) {
      if (err instanceof LadderExhaustedError) throw new Refused(409, err.message);
      throw err;
    }
  }

  private teamsCreate(body: Record<string, unknown>): AdminResult {
    this.requireWorkspace();
    const parentRaw = orDefault(body, "parent_team_id", "");
    const parent = typeof parentRaw === "string" && parentRaw !== "" ? parentRaw : null;
    if (parent !== null) this.requireTeamAdmin(parent);
    else this.requireWorkspaceAdmin();
    const rawName = orDefault(body, "name", "");
    const name = typeof rawName === "string" ? strip(rawName) : "";
    const descriptionRaw = orDefault(body, "description", "");
    const description = typeof descriptionRaw === "string" ? strip(descriptionRaw) : "";
    return this.ctx.transaction(() => {
      if (!name) throw new Refused(422, "Team name is required");
      let path: string;
      const id = crypto.randomUUID();
      if (parent !== null) {
        const p = this.sql.exec<{ path: string }>("SELECT path FROM teams WHERE id = ?", parent).toArray()[0];
        if (p === undefined) throw new Refused(422, "Parent team not found");
        path = `${p.path}.${id}`;
      } else {
        path = id;
      }
      const level = this.teamLevel(parent);
      this.sql.exec(
        "INSERT INTO teams (id, name, description, parent_id, level, path, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        id, name, description, parent, level, path, Date.now(),
      );
      this.ctx.audit("security", "team_created", `Created team "${pyStr(body["name"])}"`, this.caller.userId);
      return ok({ id, name, description, parent_team_id: parent, level, members: [], nodes: [] });
    });
  }

  private teamsDelete(teamId: string): AdminResult {
    // The server answers a caller with no workspace with a 500 (its audit write gets no org);
    // this answers as the neighbouring endpoints do.
    this.requireWorkspace();
    const row = this.sql.exec<{ parent_id: string | null }>("SELECT parent_id FROM teams WHERE id = ?", teamId).toArray()[0];
    if (row !== undefined && row.parent_id !== null) this.requireTeamAdmin(teamId);
    else this.requireWorkspaceAdmin();
    this.ctx.transaction(() => {
      // Its sub-teams, members, nodes and collaborations go with it (ON DELETE CASCADE).
      const deleted = this.sql.exec("DELETE FROM teams WHERE id = ?", teamId).rowsWritten;
      if (deleted > 0) this.ctx.bumpEpoch();
      this.ctx.audit("security", "team_deleted", `Deleted team ${teamId}`, this.caller.userId);
    });
    return ok({ deleted: teamId });
  }

  private collaborationAdd(teamId: string, body: Record<string, unknown>): AdminResult {
    this.requireWorkspace();
    this.requireTeamAdmin(teamId);
    const sharedRaw = orDefault(body, "shared_with_team_id", "");
    const maxRaw = orDefault(body, "max_clearance", "A");
    const shared = typeof sharedRaw === "string" ? strip(sharedRaw) : "";
    const max = typeof maxRaw === "string" ? strip(maxRaw) : "A";
    if (!shared) throw new Refused(422, "shared_with_team_id is required");
    if (shared === teamId) throw new Refused(422, "A team cannot collaborate with itself");
    const exists = (id: string) => this.sql.exec("SELECT 1 FROM teams WHERE id = ?", id).toArray().length > 0;
    if (!exists(shared) || !exists(teamId)) throw new Refused(404, "Team not found");
    this.ctx.transaction(() => {
      this.sql.exec(
        "INSERT INTO team_collaborations (team_id, shared_with_team_id, max_clearance, created_at, created_by) VALUES (?, ?, ?, ?, ?)"
        + " ON CONFLICT (team_id, shared_with_team_id) DO UPDATE SET max_clearance = excluded.max_clearance",
        teamId, shared, max, Date.now(), this.caller.userId,
      );
      this.ctx.bumpEpoch();
      this.ctx.audit("security", "team_collaboration_added", `Team ${teamId} shared with team ${shared} at max clearance ${max}`, this.caller.userId);
    });
    return ok({ team_id: teamId, shared_with_team_id: shared, max_clearance: max });
  }

  private collaborationRemove(teamId: string, sharedWith: string): AdminResult {
    this.requireWorkspace();
    this.requireTeamAdmin(teamId);
    this.ctx.transaction(() => {
      const removed = this.sql.exec("DELETE FROM team_collaborations WHERE team_id = ? AND shared_with_team_id = ?", teamId, sharedWith).rowsWritten;
      if (removed > 0) this.ctx.bumpEpoch();
      this.ctx.audit("security", "team_collaboration_removed", `Team ${teamId} stopped sharing with team ${sharedWith}`, this.caller.userId);
    });
    return ok({ deleted: true });
  }

  // --- Nodes (routers/classification.py) --------------------------------------------------

  private nodeAccess(nodeName: string, body: Record<string, unknown>): AdminResult {
    this.requireAdminRole();
    const before = this.node(nodeName);
    // Strings or null by now: routes.ts judged the body as the server's model does.
    const scope = typeof body["scope"] === "string" ? body["scope"] : null;
    if (scope !== null && scope !== "company" && scope !== "team") throw new Refused(400, "scope must be 'company' or 'team'");
    let level: string | null = null;
    const raw = typeof body["min_clearance"] === "string" ? body["min_clearance"] : null;
    if (raw !== null) {
      try {
        level = parseClearance(raw);
      } catch {
        throw new Refused(400, `invalid clearance: ${pyRepr(raw)}`);
      }
      if (lenientScore(level) > this.ceiling()) {
        throw new Refused(403, `You cannot set a node's floor to ${this.positionLabel(level)} — it is above your own position`);
      }
    }
    return this.ctx.transaction(() => {
      if (scope !== null) this.sql.exec("UPDATE nodes SET scope = ? WHERE id = ?", scope, before.id);
      if (level !== null) this.sql.exec("UPDATE nodes SET floor = ? WHERE id = ?", level, before.id);
      const changes: string[] = [];
      if (scope !== null && before.scope !== scope) changes.push(`scope ${before.scope} → ${scope}`);
      if (level !== null && before.floor !== level) changes.push(`floor ${before.floor || "A"} → ${level}`);
      if (changes.length > 0) {
        const epoch = this.ctx.bumpEpoch();
        this.ctx.audit("security", "node_access_changed", `Node ${nodeName}: ${changes.join(", ")}`, this.caller.userId);
        if (level !== null) {
          this.ctx.effect(`node:${this.ctx.orgId}:${before.id}`, "node_config", { epoch, floor: level, issuer: this.ctx.issuer });
        }
      }
      const after = this.sql.exec<{ name: string; scope: string; floor: string }>("SELECT name, scope, floor FROM nodes WHERE id = ?", before.id).one();
      return ok({ node_name: after.name, scope: after.scope, min_clearance: after.floor });
    });
  }

  /**
   * POST /relay/nodes/{node}/remove: a person may remove their own computer; anything else
   * (someone else's computer, a server) is an admin's.
   */
  private async nodeRemove(nodeName: string): Promise<AdminResult> {
    const found = this.findNode(nodeName);
    const mine = found !== undefined && found.kind === "computer" && found.owner_user_id === this.caller.userId && this.member() !== undefined;
    if (!mine) this.requireAdminRole();
    const node = this.node(nodeName);
    this.ctx.transaction(() => {
      this.sql.exec("DELETE FROM team_nodes WHERE node_id = ?", node.id);
      // Clearing the device key is what revokes it: the node can no longer connect.
      this.sql.exec("UPDATE nodes SET status = 'inactive', device_public_key = NULL WHERE id = ?", node.id);
      this.ctx.bumpEpoch();
      this.ctx.effect(`node:${this.ctx.orgId}:${node.id}`, "revoke", {});
    });
    const notified = await this.ctx.command(node.id, { type: "deregister" });
    this.ctx.transaction(() => {
      this.ctx.audit("system", "node_removed", `Removed node ${nodeName} from the mesh`, this.caller.userId);
    });
    return ok({ success: true, notified });
  }

  /** classification._require_node_admin: the node's owner, a workspace admin, or an admin of a team it is in. */
  private requireNodeAdmin(nodeName: string): NodeRow {
    if (this.member() === undefined) throw new Refused(403, "Not a member of any workspace");
    const node = this.node(nodeName);
    if (node.owner_user_id !== this.caller.userId && this.member()?.role !== "admin") {
      const ws = this.workspace();
      const teams = this.sql.exec<{ team_id: string }>("SELECT team_id FROM team_nodes WHERE node_id = ?", node.id).toArray();
      if (!teams.some((t) => isTeamAdmin(ws, this.caller.userId, t.team_id))) throw new Refused(403, "Not authorized to restart this node");
    }
    return node;
  }

  /** WS /relay/nodes/{node}/logs: the node a watcher may tail, by the restart's rule. Throws {@link Refused}. */
  nodeWatcher(nodeName: string): string {
    return this.requireNodeAdmin(nodeName).id;
  }

  private async nodeRestart(nodeName: string): Promise<AdminResult> {
    const node = this.requireNodeAdmin(nodeName);
    const isOwner = node.owner_user_id === this.caller.userId;
    if (!(await this.ctx.command(node.id, { type: "full_restart" }))) throw new Refused(503, `Node ${pyRepr(nodeName)} is not currently connected`);
    this.ctx.transaction(() => {
      this.ctx.audit(
        "system", "node_full_restart_requested", `Full restart requested for node ${nodeName} (caller: ${isOwner ? "owner" : "admin"})`, this.caller.userId,
      );
    });
    return ok({ success: true });
  }

  // --- Classifications (routers/classification.py, services/classification.py) ------------

  /** classification._enforce_grant_cap: no level above the caller's own clearance; the owner is not exempt. */
  private capLevels(levels: readonly unknown[]): void {
    const ceiling = this.ceiling();
    for (const level of levels) {
      if (typeof level === "string" && level && lenientScore(level) > ceiling) {
        throw new Refused(403, `You cannot classify content at ${this.positionLabel(level)} — it is above your own position`);
      }
    }
  }

  private async rulesOf(nodeName: string, op: RulesOp): Promise<AdminResult> {
    this.requireAdminRole();
    const node = this.node(nodeName);
    return ok(await this.withEmails(JSON.parse(await this.ctx.rules(node.id, op)) as unknown));
  }

  /** What a rules write answered: the new rules, or (a stale expected_version) a 409 carrying the current ones. */
  private async rulesWritten(text: string): Promise<AdminResult> {
    const parsed = JSON.parse(text) as { stale?: unknown };
    if (parsed.stale === undefined) return ok(await this.withEmails(parsed));
    return {
      status: 409,
      body: { detail: "The rules changed since you loaded them; nothing was saved.", current: await this.withEmails(parsed.stale) },
    };
  }

  /** Apply now: the node is told its rules' version again, and pulls them if it is behind. */
  private async rulesApply(nodeName: string): Promise<AdminResult> {
    this.requireAdminRole();
    const node = this.node(nodeName);
    const { pushed } = JSON.parse(await this.ctx.rules(node.id, { op: "push" })) as { pushed: boolean };
    return ok(pushed ? { pushed: true } : { pushed: false, reason: "offline" });
  }

  private async rulesReplace(nodeName: string, raw: readonly Record<string, unknown>[], expected: number): Promise<AdminResult> {
    this.requireAdminRole();
    const node = this.node(nodeName);
    this.capLevels(raw.map((e) => e["level"]));
    let entries;
    try {
      entries = raw.map((e) => normaliseEntry(e));
      const seen = new Set<string>();
      for (const e of entries) {
        const key = JSON.stringify([e.path, e.line_start, e.line_end]);
        if (seen.has(key)) throw new EntryError(`duplicate rule for ${e.path} lines ${String(e.line_start)}-${String(e.line_end)}`);
        seen.add(key);
      }
    } catch (err) {
      if (err instanceof EntryError) throw new Refused(400, err.message);
      throw err;
    }
    return await this.rulesWritten(await this.ctx.rules(node.id, { op: "replace", entries, actor: this.caller.userId, expected }));
  }

  private async rulesUpsert(nodeName: string, body: Record<string, unknown>): Promise<AdminResult> {
    this.requireAdminRole();
    const node = this.node(nodeName);
    this.capLevels([body["level"]]);
    const level = body["level"];
    const remove = level === null || level === "";
    let entry;
    try {
      entry = normaliseEntry({ ...body, level: typeof level === "string" && level !== "" ? level : "A" });
    } catch (err) {
      if (err instanceof EntryError) throw new Refused(400, err.message);
      throw err;
    }
    // parseAdmin has checked it: a non-negative integer.
    const expected = body["expected_version"] as number;
    return await this.rulesWritten(await this.ctx.rules(node.id, { op: "upsert", entry, remove, actor: this.caller.userId, expected }));
  }

  // --- People: the endpoints with someone's email (P7) ------------------------------------

  /** A live member found by email (a deleted one is hidden, as the server's joins hid them). */
  private async person(email: string): Promise<PersonRow | undefined> {
    const bidx = await this.ctx.emailIndex(email);
    return this.sql.exec<PersonRow>(
      "SELECT user_id, email_enc, activated, deleted_at, deleted_by_user_id, deleted_with_org FROM people WHERE email_bidx = ?", bidx,
    ).toArray()[0];
  }

  private async livePerson(email: string): Promise<PersonRow | undefined> {
    const p = await this.person(email);
    return p !== undefined && p.deleted_at === null ? p : undefined;
  }

  /** Every live person's email and name (null if they have none), by user id. */
  private async people(userIds?: readonly string[]): Promise<Map<string, { email: string; name: string | null }>> {
    const rows = this.sql.exec<{ user_id: string; email_enc: string; name_enc: string | null }>(
      "SELECT user_id, email_enc, name_enc FROM people WHERE deleted_at IS NULL",
    ).toArray();
    const wanted = userIds === undefined ? null : new Set(userIds);
    const out = new Map<string, { email: string; name: string | null }>();
    for (const r of rows) {
      if (wanted !== null && !wanted.has(r.user_id)) continue;
      out.set(r.user_id, { email: await this.ctx.openEmail(r.user_id, r.email_enc), name: await this.openName(r.user_id, r.name_enc) });
    }
    return out;
  }

  private async openName(userId: string, sealed: string | null): Promise<string | null> {
    return sealed === null ? null : this.ctx.openName(userId, sealed);
  }

  /** relay._db_build_team: the team's live members by email, and its nodes by name. */
  private async teamDict(team: TeamRow): Promise<Record<string, unknown>> {
    const members = this.sql.exec<{ user_id: string; role: string; clearance: string }>(
      "SELECT user_id, role, clearance FROM team_members WHERE team_id = ? ORDER BY added_at, user_id", team.id,
    ).toArray();
    const people = await this.people(members.map((m) => m.user_id));
    const nodes = this.sql.exec<{ name: string }>(
      "SELECT n.name FROM team_nodes tn JOIN nodes n ON n.id = tn.node_id WHERE tn.team_id = ? AND n.name IS NOT NULL ORDER BY n.name", team.id,
    ).toArray().map((r) => r.name);
    return {
      id: team.id, name: team.name, description: team.description, parent_team_id: team.parent_id, level: team.level,
      members: members.flatMap((m) => {
        const p = people.get(m.user_id);
        return p === undefined ? [] : [{ email: p.email, name: p.name, role: m.role, clearance: m.clearance }];
      }),
      nodes,
    };
  }

  private teamRow(teamId: string): TeamRow | undefined {
    return this.sql.exec<TeamRow>("SELECT id, name, description, parent_id, level FROM teams WHERE id = ?", teamId).toArray()[0];
  }

  private async teamOr404(teamId: string): Promise<AdminResult> {
    const team = this.teamRow(teamId);
    if (team === undefined) throw new Refused(404, "Team not found");
    return ok(await this.teamDict(team));
  }

  /** GET /relay/workspace-users (and /relay/users): every live member, by email, with their name. */
  private async usersList(): Promise<AdminResult> {
    this.requireWorkspace();
    const rows = this.sql.exec<{ user_id: string; role: string; clearance: string; tag: string | null; activated: number; email_enc: string; name_enc: string | null }>(
      "SELECT m.user_id, m.role, m.clearance, m.tag, p.activated, p.email_enc, p.name_enc FROM members m JOIN people p ON p.user_id = m.user_id WHERE p.deleted_at IS NULL",
    ).toArray();
    const out: { email: string; name: string | null; role: string; clearance: string; tag: string | null; status: string; last_seen: null }[] = [];
    for (const r of rows) {
      out.push({
        email: await this.ctx.openEmail(r.user_id, r.email_enc), name: await this.openName(r.user_id, r.name_enc), role: r.role, clearance: r.clearance, tag: r.tag,
        status: r.activated === 1 ? "active" : "pending", last_seen: null,
      });
    }
    return ok(out.sort((a, b) => (a.email < b.email ? -1 : a.email > b.email ? 1 : 0)));
  }

  /** POST /relay/workspace-users/clearance: a member's workspace role and baseline clearance. */
  private async usersClearance(body: Record<string, unknown>): Promise<AdminResult> {
    const email = bodyEmail(body);
    if (email === null) throw new Refused(422, "email is required");
    const role = body["role"];
    const clearance = body["clearance"];
    if (role !== undefined && role !== null && role !== "admin" && role !== "user") throw new Refused(400, "role must be 'admin' or 'user'");
    this.requireWorkspace();
    this.requireWorkspaceAdmin();
    if (typeof clearance === "string") this.grantCap(clearance);
    const p = await this.person(email);
    const updates: string[] = [];
    const params: unknown[] = [];
    if (typeof role === "string") {
      updates.push("role = ?");
      params.push(role);
    }
    if (typeof clearance === "string") {
      updates.push("clearance = ?");
      params.push(clearance);
    }
    if (updates.length > 0) {
      this.ctx.transaction(() => {
        if (p !== undefined) {
          this.sql.exec(`UPDATE members SET ${updates.join(", ")} WHERE user_id = ?`, ...params, p.user_id);
          this.ctx.bumpEpoch();
        }
        this.ctx.audit("security", "workspace_user_updated",
          `Updated ${named(p)}${typeof role === "string" ? ` to role ${role}` : ""}${typeof clearance === "string" && clearance ? `, clearance ${clearance}` : ""}`,
          this.caller.userId);
      });
    }
    return ok({ success: true, email });
  }

  /** POST /relay/users/{email}/tag: a workspace admin, or a manager of one of the person's teams. */
  private async usersTag(email: string, body: Record<string, unknown>): Promise<AdminResult> {
    this.requireWorkspace();
    const raw = orDefault(body, "tag", "");
    const tag = (typeof raw === "string" ? strip(raw) : "") || null;
    const p = await this.person(email);
    if (this.caller.userId !== this.ctx.ownerId && this.member()?.role !== "admin") {
      const teams = p === undefined ? [] : this.sql.exec<{ team_id: string }>("SELECT team_id FROM team_members WHERE user_id = ?", p.user_id).toArray();
      const ws = this.workspace();
      if (!teams.some((t) => isTeamManager(ws, this.caller.userId, t.team_id))) {
        throw new Refused(403, "Admin, or manager/admin of one of this user's teams, required");
      }
    }
    if (p !== undefined) this.ctx.transaction(() => { this.sql.exec("UPDATE members SET tag = ? WHERE user_id = ?", tag, p.user_id); });
    return ok({ email, tag });
  }

  /** GET /relay/users/{email}/teams: every team the person is in, by name. */
  private async usersTeams(email: string): Promise<AdminResult> {
    this.requireWorkspace();
    const p = await this.person(email);
    if (p === undefined) return ok([]);
    const rows = this.sql.exec<{ id: string; name: string; parent_id: string | null; role: string; clearance: string }>(
      "SELECT t.id, t.name, t.parent_id, tm.role, tm.clearance FROM team_members tm JOIN teams t ON t.id = tm.team_id WHERE tm.user_id = ? ORDER BY t.name",
      p.user_id,
    ).toArray();
    return ok(rows.map((r) => ({ id: r.id, name: r.name, parent_team_id: r.parent_id, role: r.role, clearance: r.clearance })));
  }

  /** GET /relay/workspace-users/pending-deletions (account_lifecycle.list_pending_deletions). */
  private async pendingDeletions(): Promise<AdminResult> {
    this.requireWorkspace();
    const since = Date.now() - this.ctx.graceMs;
    const rows = this.sql.exec<PersonRow>(
      "SELECT p.user_id, p.email_enc, p.activated, p.deleted_at, p.deleted_by_user_id, p.deleted_with_org FROM people p JOIN members m ON m.user_id = p.user_id"
      + " WHERE p.deleted_by_user_id IS NOT NULL AND p.deleted_at > ? ORDER BY p.deleted_at",
      since,
    ).toArray();
    const ws = this.workspace();
    const all = workspaceRank(ws, this.caller.userId) >= 3;
    const out: { email: string; deleted_at: string; purge_at: string; deleted_by: string | null }[] = [];
    for (const r of rows) {
      if (!all && r.deleted_by_user_id !== this.caller.userId) continue;
      const deleter = r.deleted_by_user_id === null ? undefined : this.sql.exec<{ user_id: string; email_enc: string }>(
        "SELECT user_id, email_enc FROM people WHERE user_id = ?", r.deleted_by_user_id,
      ).toArray()[0];
      out.push({
        email: await this.ctx.openEmail(r.user_id, r.email_enc),
        deleted_at: iso(r.deleted_at ?? 0), purge_at: iso((r.deleted_at ?? 0) + this.ctx.graceMs),
        deleted_by: deleter === undefined ? null : await this.ctx.openEmail(deleter.user_id, deleter.email_enc),
      });
    }
    // Oldest first, then by email (the server's ORDER BY a.deleted_at, a.email).
    return ok(out.sort((a, b) => a.deleted_at.localeCompare(b.deleted_at) || a.email.localeCompare(b.email)));
  }

  /** GET /relay/teams: every team, by name, with members and nodes. */
  private async teamsList(): Promise<AdminResult> {
    this.requireWorkspace();
    const teams = this.sql.exec<TeamRow>("SELECT id, name, description, parent_id, level FROM teams ORDER BY name").toArray();
    const out: Record<string, unknown>[] = [];
    for (const t of teams) out.push(await this.teamDict(t));
    return ok(out);
  }

  /** GET /relay/teams/tree (teams.get_visible_root_team_ids, teams.fetch_team_tree). */
  private async teamsTree(): Promise<AdminResult> {
    this.requireWorkspace();
    const teams = this.sql.exec<TeamRow & { path: string }>("SELECT id, name, description, parent_id, level, path FROM teams").toArray();
    const byId = new Map(teams.map((t) => [t.id, t]));
    let roots: string[];
    if (this.caller.userId === this.ctx.ownerId || this.member()?.role === "admin") {
      roots = teams.filter((t) => t.parent_id === null).map((t) => t.id);
    } else {
      const own = this.sql.exec<{ team_id: string }>("SELECT team_id FROM team_members WHERE user_id = ?", this.caller.userId).toArray().map((r) => r.team_id);
      const ownSet = new Set(own);
      // A team under another the caller is in would be drawn twice: it is not a root.
      roots = own.filter((id) => {
        const path = byId.get(id)?.path ?? "";
        return ![...ownSet].some((a) => a !== id && path.startsWith(`${byId.get(a)?.path ?? "\u0000"}.`));
      });
    }
    const members = this.sql.exec<{ team_id: string; user_id: string; role: string; clearance: string }>(
      "SELECT team_id, user_id, role, clearance FROM team_members ORDER BY added_at, user_id",
    ).toArray();
    const people = await this.people();
    const collabs = this.sql.exec<{ team_id: string; shared_with_team_id: string; max_clearance: string; name: string }>(
      "SELECT c.team_id, c.shared_with_team_id, c.max_clearance, t.name FROM team_collaborations c JOIN teams t ON t.id = c.shared_with_team_id",
    ).toArray();
    const children = new Map<string, string[]>();
    for (const t of teams) {
      if (t.parent_id !== null) children.set(t.parent_id, [...(children.get(t.parent_id) ?? []), t.id]);
    }
    const byLevel = (a: string, b: string) => lenientScore(byId.get(b)?.level) - lenientScore(byId.get(a)?.level);
    const build = (id: string): Record<string, unknown> => {
      const t = byId.get(id);
      if (t === undefined) return {};
      return {
        id: t.id, name: t.name, description: t.description, parent_team_id: t.parent_id, level: t.level,
        members: members.filter((m) => m.team_id === id).flatMap((m) => {
          const p = people.get(m.user_id);
          return p === undefined ? [] : [{ email: p.email, name: p.name, role: m.role, clearance: m.clearance }];
        }),
        collaborates_with: collabs.filter((c) => c.team_id === id).map((c) => ({ team_id: c.shared_with_team_id, name: c.name, max_clearance: c.max_clearance })),
        children: [...(children.get(id) ?? [])].sort(byLevel).map(build),
      };
    };
    return ok(roots.filter((r) => byId.has(r)).sort(byLevel).map(build));
  }

  private async teamGet(teamId: string): Promise<AdminResult> {
    return this.teamOr404(teamId);
  }

  /** PATCH /relay/teams/{id}: a new name and/or description (a branch admin). */
  private async teamRename(teamId: string, body: Record<string, unknown>): Promise<AdminResult> {
    this.requireWorkspace();
    this.requireTeamAdmin(teamId);
    const rawName = orDefault(body, "name", "");
    const name = typeof rawName === "string" ? strip(rawName) : "";
    const description = typeof body["description"] === "string" ? strip(body["description"]) : null;
    const team = this.teamRow(teamId);
    if (team === undefined) throw new Refused(404, "Team not found");
    this.ctx.transaction(() => {
      if (name) this.sql.exec("UPDATE teams SET name = ? WHERE id = ?", name, teamId);
      if (description !== null) this.sql.exec("UPDATE teams SET description = ? WHERE id = ?", description, teamId);
      if (name) this.ctx.audit("security", "team_renamed", `Renamed team to "${name}"`, this.caller.userId);
    });
    return this.teamOr404(teamId);
  }

  /** POST /relay/teams/{id}/members: add (or update) a member, their active nodes with them, and mail them. */
  private async memberAdd(teamId: string, body: Record<string, unknown>): Promise<AdminResult> {
    const email = typeof body["email"] === "string" ? strip(body["email"]).toLowerCase() : "";
    const role = body["role"] ?? "member";
    if (typeof role !== "string" || !(TEAM_MEMBER_ROLES as readonly string[]).includes(role)) {
      throw new Refused(400, `role must be one of ${TEAM_ROLES_REPR}`);
    }
    this.requireWorkspace();
    const team = this.teamRow(teamId);
    const rawClearance = orDefault(body, "clearance", "");
    // No clearance given: the team's own level, as a new member starts at their team's baseline.
    const clearance = typeof rawClearance === "string" && rawClearance !== "" ? rawClearance : (team?.level ?? "A") || "A";
    this.requireTeamManager(teamId);
    this.grantCap(clearance);
    if (team === undefined) throw new Refused(404, "Team not found");
    const p = email === "" ? undefined : await this.livePerson(email);
    if (p === undefined) throw new Refused(404, "That user is not in this workspace.");
    this.ctx.transaction(() => {
      this.sql.exec(
        "INSERT INTO team_members (team_id, user_id, role, clearance, added_at) VALUES (?, ?, ?, ?, ?)"
        + " ON CONFLICT (team_id, user_id) DO UPDATE SET role = excluded.role, clearance = excluded.clearance",
        teamId, p.user_id, role, clearance, Date.now(),
      );
      this.sql.exec(
        "INSERT OR IGNORE INTO team_nodes (team_id, node_id) SELECT ?, id FROM nodes WHERE owner_user_id = ? AND status = 'active' AND name IS NOT NULL",
        teamId, p.user_id,
      );
      this.ctx.bumpEpoch();
      this.ctx.audit("security", "team_member_added", `Added ${userToken(p.user_id)} to team ${teamId} at clearance ${clearance}`, this.caller.userId);
    });
    const result = await this.teamDict(team);
    await this.ctx.mail({ kind: "team_invite", to: email, team: team.name, workspace: this.ctx.orgName || "Swarm", role, description: team.description });
    return ok(result);
  }

  /** DELETE /relay/teams/{id}/members/{email} (a manager of the team). */
  private async memberRemove(teamId: string, email: string): Promise<AdminResult> {
    this.requireWorkspace();
    this.requireTeamManager(teamId);
    const p = await this.person(email);
    this.ctx.transaction(() => {
      const removed = p === undefined ? 0 : this.sql.exec("DELETE FROM team_members WHERE team_id = ? AND user_id = ?", teamId, p.user_id).rowsWritten;
      if (removed > 0) this.ctx.bumpEpoch();
      this.ctx.audit("security", "team_member_removed", `Removed ${named(p)} from team ${teamId}`, this.caller.userId);
    });
    return this.teamOr404(teamId);
  }

  /** PATCH /relay/teams/{id}/members/{email}: clearance (a manager), and role (a branch admin). */
  private async memberUpdate(teamId: string, email: string, body: Record<string, unknown>): Promise<AdminResult> {
    const role = body["role"];
    if (role !== undefined && role !== null && (typeof role !== "string" || !(TEAM_MEMBER_ROLES as readonly string[]).includes(role))) {
      throw new Refused(400, `role must be one of ${TEAM_ROLES_REPR}`);
    }
    this.requireWorkspace();
    if (typeof role === "string") this.requireTeamAdmin(teamId);
    else this.requireTeamManager(teamId);
    const clearance = typeof body["clearance"] === "string" ? body["clearance"] : "A";
    this.grantCap(clearance);
    const p = await this.person(email);
    this.ctx.transaction(() => {
      const changed = p === undefined ? 0 : typeof role === "string"
        ? this.sql.exec("UPDATE team_members SET clearance = ?, role = ? WHERE team_id = ? AND user_id = ?", clearance, role, teamId, p.user_id).rowsWritten
        : this.sql.exec("UPDATE team_members SET clearance = ? WHERE team_id = ? AND user_id = ?", clearance, teamId, p.user_id).rowsWritten;
      if (changed > 0) this.ctx.bumpEpoch();
      this.ctx.audit("security", "team_member_clearance_changed",
        `Set ${named(p)}'s clearance in team ${teamId} to ${clearance}${typeof role === "string" ? ` and role to ${role}` : ""}`, this.caller.userId);
    });
    return this.teamOr404(teamId);
  }

  /** POST /relay/teams/{id}/nodes {node_name} (a workspace admin). */
  private async nodeAssign(teamId: string, body: Record<string, unknown>): Promise<AdminResult> {
    this.requireWorkspace();
    this.requireWorkspaceAdmin();
    const name = typeof body["node_name"] === "string" ? body["node_name"] : "";
    if (name) {
      this.ctx.transaction(() => {
        const node = this.sql.exec<{ id: string }>("SELECT id FROM nodes WHERE name = ?", name).toArray()[0];
        if (node !== undefined && this.teamRow(teamId) !== undefined
          && this.sql.exec("INSERT OR IGNORE INTO team_nodes (team_id, node_id) VALUES (?, ?)", teamId, node.id).rowsWritten > 0) {
          this.ctx.bumpEpoch();
        }
      });
    }
    return this.teamOr404(teamId);
  }

  /** DELETE /relay/teams/{id}/nodes/{node_name} (a workspace admin). */
  private async nodeUnassign(teamId: string, name: string): Promise<AdminResult> {
    this.requireWorkspace();
    this.requireWorkspaceAdmin();
    this.ctx.transaction(() => {
      const removed = this.sql.exec(
        "DELETE FROM team_nodes WHERE team_id = ? AND node_id IN (SELECT id FROM nodes WHERE name = ?)", teamId, name,
      ).rowsWritten;
      if (removed > 0) this.ctx.bumpEpoch();
    });
    return this.teamOr404(teamId);
  }

  /** A node's rules as stored name people by id: to the admin reading them, by email. */
  async withEmails(value: unknown): Promise<unknown> {
    const ids: string[] = [];
    const walk = (v: unknown, visit: (holder: Record<string, unknown>, key: string, id: string) => void): void => {
      if (Array.isArray(v)) {
        for (const item of v) walk(item, visit);
      } else if (typeof v === "object" && v !== null) {
        const holder = v as Record<string, unknown>;
        for (const [key, inner] of Object.entries(holder)) {
          if ((key === "updated_by" || key === "actor") && typeof inner === "string" && UUID.test(inner)) visit(holder, key, inner);
          else walk(inner, visit);
        }
      }
    };
    walk(value, (_h, _k, id) => ids.push(id));
    const names = await this.subjects(ids);
    walk(value, (holder, key, id) => { holder[key] = names.get(id) ?? "deleted account"; });
    return value;
  }

  /** Who an event names: their email, or "deleted account" once they are gone (the server's coalesce). */
  private async subjects(userIds: readonly string[]): Promise<Map<string, string>> {
    const emails = new Map<string, string>();
    for (const userId of new Set(userIds)) {
      const row = this.sql.exec<{ email_enc: string }>("SELECT email_enc FROM people WHERE user_id = ?", userId).toArray()[0];
      emails.set(userId, row === undefined ? "deleted account" : await this.ctx.openEmail(userId, row.email_enc));
    }
    return emails;
  }

  /** The recent events as query_events.recent shaped them. */
  private async recent(since: number, limit: number): Promise<Record<string, unknown>[]> {
    const events = recentEvents(this.sql, since, limit);
    const subjects = await this.subjects(events.map((e) => e.user_id));
    return events.map((e) => ({
      id: e.id, subject: subjects.get(e.user_id) ?? "deleted account", intent: e.intent, verticals: e.verticals,
      nodes_queried: e.nodes_queried, chunks_returned: e.chunks_returned, outcome: e.outcome, error_code: e.error_code,
      successful: e.outcome === "ok" || e.outcome === "no_results", duration_ms: e.duration_ms, ts: iso(e.ts),
    }));
  }

  /** GET /relay/metrics (query_events.summary): totals, per person by email, and the latest 20. */
  private async summary(range: string | null): Promise<Record<string, unknown>> {
    const since = sinceHour(range);
    const counts = summaryCounts(this.sql, since);
    const subjects = await this.subjects(counts.perUser.map((r) => r.user_id));
    const perUser: Record<string, { total: number; successful: number; failed: number }> = {};
    for (const r of counts.perUser) {
      const who = subjects.get(r.user_id) ?? "deleted account";
      const prev = perUser[who] ?? { total: 0, successful: 0, failed: 0 };
      perUser[who] = { total: prev.total + r.t, successful: prev.successful + r.s, failed: prev.failed + r.t - r.s };
    }
    return {
      total_queries: counts.total, successful: counts.ok, failed: counts.total - counts.ok, avg_duration_ms: counts.avgMs,
      per_user: perUser, recent: await this.recent(since, 20),
    };
  }

  /**
   * GET /relay/logs: the audit feed (security and system), and for admins the recent
   * questions (who asked about what, never the prompt), newest first. Nobody in a workspace
   * gets an empty list.
   */
  private async logs(category: string, search: string | null, limit: number): Promise<AdminResult> {
    if (!this.inWorkspace()) return ok([]);
    const needle = search?.toLowerCase() ?? null;
    const events: { id: string | number; category: string; action: string; detail: string; actor: string | null; created_at: string }[] = [];
    if (category === "all" || category === "security" || category === "system") {
      const rows = this.sql.exec<{ seq: number; category: string; action: string; detail: string; actor: string | null; at: number }>(
        "SELECT seq, category, action, detail, actor, at FROM audit WHERE (? = 'all' OR category = ?) ORDER BY at DESC, seq DESC",
        category, category,
      ).toArray();
      // Only a person's id is stored: their email is theirs, and is read here, while it lasts.
      const ids = rows.flatMap((r) => [...(r.actor !== null && UUID.test(r.actor) ? [r.actor] : []), ...[...r.detail.matchAll(USER_TOKEN)].map((m) => m[1] ?? "")]);
      const names = await this.subjects(ids);
      for (const r of rows) {
        const detail = r.detail.replace(USER_TOKEN, (_m, id: string) => names.get(id) ?? "deleted account");
        const actor = r.actor === null ? null : names.get(r.actor) ?? r.actor;
        if (needle !== null && !detail.toLowerCase().includes(needle) && !(actor ?? "").toLowerCase().includes(needle)) continue;
        events.push({ id: r.seq, category: r.category, action: r.action, detail, actor, created_at: iso(r.at) });
        if (events.length >= limit) break;
      }
    }
    const admin = this.caller.userId === this.ctx.ownerId || this.member()?.role === "admin";
    if ((category === "all" || category === "query") && admin) {
      for (const r of await this.recent(0, limit)) {
        const detail = `${String(r["subject"])} asked: ${typeof r["intent"] === "string" && r["intent"] ? r["intent"] : "a question"} (${String(r["outcome"])})`;
        if (needle !== null && !detail.toLowerCase().includes(needle)) continue;
        events.push({ id: `q-${String(r["id"])}`, category: "query", action: "query", detail, actor: String(r["subject"]), created_at: String(r["ts"]) });
      }
    }
    events.sort((a, b) => (a.created_at < b.created_at ? 1 : a.created_at > b.created_at ? -1 : 0));
    return ok(events.slice(0, limit));
  }

  /** GET /relay/nodes: the workspace's registered nodes, online or not, and whether the caller runs each. */
  /** PUT /relay/nodes/{node}/description: optional words added to what the node says of itself. */
  private nodeDescribe(nodeName: string, body: Record<string, unknown>): AdminResult {
    const node = this.requireNodeAdmin(nodeName);
    const raw = body["description"];
    if (typeof raw !== "string") throw new Refused(422, "description is required");
    const description = strip(raw);
    if (description.length > MAX_NODE_DESCRIPTION) throw new Refused(422, `description is limited to ${String(MAX_NODE_DESCRIPTION)} characters`);
    return this.ctx.transaction(() => {
      this.sql.exec("UPDATE nodes SET description = ? WHERE id = ?", description, node.id);
      this.ctx.audit("system", "node_described", `Described node ${nodeName}`, this.caller.userId);
      return ok({ node_name: nodeName, description });
    });
  }

  /**
   * GET /relay/nodes/{node}/summary: what the node holds, as counts, only of what the caller
   * may read there (RFC 0001 §10.4): a band above their level on it isn't counted at all.
   */
  private async nodeSummary(nodeName: string): Promise<AdminResult> {
    if (this.member() === undefined) throw new Refused(403, "Not a member of any workspace");
    const node = this.node(nodeName);
    const level = resolveAccess(this.sql, this.ctx.ownerId, this.caller.userId).grants.find((g) => g.nodeId === node.id)?.level;
    if (level === undefined) throw new Refused(403, "Not authorized to see this node");
    const files: Record<string, number> = {};
    for (const band of (await this.ctx.nodeStats(node.id))?.bands ?? []) {
      if (lenientScore(band.hi) > lenientScore(level)) continue;
      for (const [type, count] of Object.entries(band.files)) files[type] = (files[type] ?? 0) + count;
    }
    return ok({ node_name: nodeName, description: node.description, files });
  }

  /** GET /relay/routing: the setting, and how proven routing is: measured recall, how narrow it routes (warmth), how often it audits. */
  private async routingGet(): Promise<AdminResult> {
    this.requireAdminRole();
    const { mode, live, profiled, sessions, cited, kept, warmth, auditShare } = await this.ctx.routingStatus();
    return ok({ mode, live, profiled, sessions, recall: cited === 0 ? null : kept / cited, warmth, auditShare });
  }

  /** PUT /relay/routing: off, shadow or on. `on` routes from the first question, wide at first, and switches itself off if recall falls below 0.95. */
  private async routingSet(body: Record<string, unknown>): Promise<AdminResult> {
    this.requireAdminRole();
    const mode = body["mode"];
    if (mode !== "off" && mode !== "shadow" && mode !== "on") throw new Refused(422, "mode must be off, shadow or on");
    this.ctx.transaction(() => {
      this.ctx.setRoutingMode(mode);
      this.ctx.audit("security", "routing_mode_changed", `Set routing to ${mode}`, this.caller.userId);
    });
    return this.routingGet();
  }

  private async nodesList(): Promise<AdminResult> {
    if (!this.inWorkspace()) throw new Refused(404, "No orchestrator registered");
    const rows = this.sql.exec<{ id: string; name: string; owner_user_id: string; kind: string; floor: string; scope: string; description: string; online: number | null }>(
      "SELECT n.id, n.name, n.owner_user_id, n.kind, n.floor, n.scope, n.description, p.online FROM nodes n LEFT JOIN presence p ON p.node_id = n.id"
      + " WHERE n.name IS NOT NULL AND n.status = 'active' ORDER BY n.name",
    ).toArray();
    // A computer's owner by email; a server has none (it is the workspace's).
    const emails = new Map<string, string>();
    for (const r of rows) {
      if (r.kind !== "computer" || emails.has(r.owner_user_id)) continue;
      const person = this.sql.exec<{ email_enc: string }>("SELECT email_enc FROM people WHERE user_id = ?", r.owner_user_id).toArray()[0];
      if (person !== undefined) emails.set(r.owner_user_id, await this.ctx.openEmail(r.owner_user_id, person.email_enc));
    }
    return ok(rows.map((r) => ({
      name: r.name, status: r.online === 1 ? "online" : "offline", sources: [], compute_score: 0,
      min_clearance: r.floor || "A", scope: r.scope || "company", owned_by_caller: r.kind === "computer" && r.owner_user_id === this.caller.userId,
      description: r.description, node_id: r.id, kind: r.kind === "server" ? "server" : "computer",
      owner: r.kind === "server" ? null : (emails.get(r.owner_user_id) ?? null),
    })));
  }

  /** GET /relay/users/{email}/clearance-map: what a person can read, node by node (an admin's readout). */
  private async clearanceMap(email: string): Promise<AdminResult> {
    if (this.member()?.role !== "admin") throw new Refused(403, "Admin role required");
    const p = await this.person(email);
    const access = p === undefined ? { grants: [], belowFloor: [] } : resolveAccess(this.sql, this.ctx.ownerId, p.user_id);
    const names = new Map(this.sql.exec<{ id: string; name: string | null }>("SELECT id, name FROM nodes").toArray().map((r) => [r.id, r.name ?? ""]));
    return ok({
      email,
      nodes: [...access.grants].sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0))
        .map((g) => ({ node_name: g.name, clearance: g.level, scope: g.scope })),
      denied: access.belowFloor.map((id) => ({ node_name: names.get(id) ?? "", reason: "below_floor" })),
    });
  }

  /**
   * POST /aligner/register: the caller's computer, made or updated, with its device key.
   * A computer is the caller's and its device public key: the same key is the same computer
   * (renamed, registered again), a different key a new one if the person is under their plan's
   * per-person limit and the workspace under its total. A computer from before device keys (no
   * key, still active) is reused as the person's, and takes the key. A removed one coming back
   * is new. Returns what the response names; throws {@link Refused} as the server did.
   */
  registerNode(nodeName: string, devicePublicKey: string | null, limits: NodeLimits | null = null): Registered {
    const member = this.member();
    if (member === undefined) throw new Refused(403, "Not authorised for any swarm");
    const name = strip(nodeName) || this.caller.email.split("@")[0] || "node";
    return this.ctx.transaction(() => {
      const now = Date.now();
      type Existing = { id: string; device_public_key: string | null };
      let existing: Existing | undefined;
      if (devicePublicKey !== null) {
        existing = this.sql.exec<Existing>(
          "SELECT id, device_public_key FROM nodes WHERE owner_user_id = ? AND kind = 'computer' AND device_public_key = ?", this.caller.userId, devicePublicKey,
        ).toArray()[0];
      }
      existing ??= this.sql.exec<Existing>(
        "SELECT id, device_public_key FROM nodes WHERE owner_user_id = ? AND kind = 'computer' AND status = 'active' AND device_public_key IS NULL ORDER BY created_at LIMIT 1",
        this.caller.userId,
      ).toArray()[0];
      // A call without a key can't say which machine it is, so it never makes another: it is
      // the person's most recent computer again (a new one only if they have none).
      if (devicePublicKey === null) {
        existing ??= this.sql.exec<Existing>(
          "SELECT id, device_public_key FROM nodes WHERE owner_user_id = ? AND kind = 'computer' AND status = 'active' ORDER BY registered_at DESC LIMIT 1",
          this.caller.userId,
        ).toArray()[0];
      }
      this.takeName(name, existing?.id ?? null);
      // The plan's limits, in the same transaction as the write: registering the same computer
      // again (any name) is never another one; a removed one coming back is.
      if (existing === undefined && limits !== null) {
        if (limits.perPerson !== null && this.personalCount(this.caller.userId) >= limits.perPerson) throw planLimit("per_person", limits.perPerson);
        if (limits.computers !== null && this.computerCount() >= limits.computers) throw planLimit("computers", limits.computers);
      }
      const nodeId = existing?.id ?? crypto.randomUUID();
      if (existing === undefined) {
        this.sql.exec(
          "INSERT INTO nodes (id, name, owner_user_id, kind, status, device_public_key, registered_at, created_at) VALUES (?, ?, ?, 'computer', 'active', ?, ?, ?)",
          nodeId, name, this.caller.userId, devicePublicKey, now, now,
        );
      } else {
        this.sql.exec(
          "UPDATE nodes SET name = ?, status = 'active', registered_at = ?, device_public_key = coalesce(?, device_public_key) WHERE id = ?",
          name, now, devicePublicKey, nodeId,
        );
      }
      this.ctx.bumpEpoch();
      const row = this.sql.exec<{ floor: string; scope: string; device_public_key: string | null }>(
        "SELECT floor, scope, device_public_key FROM nodes WHERE id = ?", nodeId,
      ).one();
      return {
        nodeId, nodeName: name, role: member.role, clearance: member.clearance, floor: row.floor || "A", scope: row.scope || "company",
        deviceKey: row.device_public_key !== null,
        keyChanged: existing !== undefined && devicePublicKey !== null && existing.device_public_key !== null && existing.device_public_key !== devicePublicKey,
      };
    });
  }

  /** A node name is unique workspace-wide: refuse an active node's, free a removed one's. `self` keeps its own. */
  private takeName(name: string, self: string | null): void {
    const clash = this.sql.exec<{ id: string; status: string }>("SELECT id, status FROM nodes WHERE name = ? AND id <> ?", name, self ?? "").toArray()[0];
    if (clash === undefined) return;
    if (clash.status === "active") throw new Refused(409, `Node name ${pyRepr(name)} is already taken in this workspace`);
    this.sql.exec("UPDATE nodes SET name = NULL WHERE id = ?", clash.id);
  }

  /**
   * POST /relay/server-nodes/enroll-key (a workspace admin): a key that enrolls one server,
   * good for a day. Only its hash is kept. The plan's servers limit counts the servers there
   * are and the keys still open, so keys can't be hoarded past it.
   */
  async createServerKey(limit: number | null): Promise<{ key: string; expiresAt: number }> {
    this.requireWorkspace();
    this.requireWorkspaceAdmin();
    const secret = randomToken();
    const hash = await sha256Hex(secret);
    return this.ctx.transaction(() => {
      const now = Date.now();
      // Keys long dead are forgotten; the rest of the table is what holds places.
      this.sql.exec("DELETE FROM server_enroll_keys WHERE expires_at < ?", now - 7 * 24 * 3600 * 1000);
      const open = this.sql.exec<{ n: number }>("SELECT count(*) AS n FROM server_enroll_keys WHERE used = 0 AND expires_at > ?", now).one().n;
      if (limit !== null && this.serverCount() + open >= limit) throw planLimit("servers", limit);
      const expiresAt = now + ENROLL_KEY_TTL_MS;
      this.sql.exec("INSERT INTO server_enroll_keys (token_hash, expires_at, used, created_by, created_at) VALUES (?, ?, 0, ?, ?)", hash, expiresAt, this.caller.userId, now);
      this.ctx.audit("security", "server_key_created", `${userToken(this.caller.userId)} made a server enrollment key`, this.caller.userId);
      return { key: `${this.ctx.orgId}.${secret}`, expiresAt };
    });
  }

  /**
   * POST /aligner/enroll: a server joins with a key (no one is signed in; the key is the
   * credential). Any key that is not good, whatever is wrong with it, is the same 403. The
   * server is a workspace-owned node (kind 'server', owner `server:<uuid>`), company-wide
   * at the lowest floor, and the key is spent only when it enrolled.
   */
  async enrollServer(secret: string, nodeName: string, devicePublicKey: string, limits: NodeLimits | null): Promise<Registered> {
    const hash = await sha256Hex(secret);
    return this.ctx.transaction(() => {
      const now = Date.now();
      const key = this.sql.exec("SELECT 1 FROM server_enroll_keys WHERE token_hash = ? AND used = 0 AND expires_at > ?", hash, now).toArray();
      if (key.length === 0) throw new Refused(403, "This enrollment key is not valid. Ask an admin for a new one.");
      const name = strip(nodeName) || "server";
      this.takeName(name, null);
      // This key holds a place of the servers limit itself: the others are the active servers.
      if (limits?.servers != null && this.serverCount() >= limits.servers) throw planLimit("servers", limits.servers);
      if (limits?.computers != null && this.computerCount() >= limits.computers) throw planLimit("computers", limits.computers);
      const nodeId = crypto.randomUUID();
      this.sql.exec(
        "INSERT INTO nodes (id, name, owner_user_id, kind, scope, floor, status, device_public_key, registered_at, created_at) VALUES (?, ?, ?, 'server', 'company', 'A', 'active', ?, ?, ?)",
        nodeId, name, `${SERVER_OWNER_PREFIX}${crypto.randomUUID()}`, devicePublicKey, now, now,
      );
      this.sql.exec("UPDATE server_enroll_keys SET used = 1 WHERE token_hash = ?", hash);
      this.ctx.bumpEpoch();
      this.ctx.audit("security", "server_enrolled", `Enrolled server ${name}`, null);
      return { nodeId, nodeName: name, role: "node", clearance: "A", floor: "A", scope: "company", deviceKey: true, keyChanged: false };
    });
  }

  // --- People across objects: what control does between these checks (P7) ----------------

  /**
   * POST /relay/workspace-users/add, before anything is written anywhere: the body, then
   * the caller's standing and grant cap. Returns what was asked, or throws {@link Refused}.
   */
  async checkAdd(body: Record<string, unknown>, limit: number | null = null): Promise<{ email: string; role: "admin" | "user"; clearance: string; room: boolean }> {
    const email = bodyEmail(body);
    const role = body["role"] ?? "user";
    const clearance = body["clearance"] ?? "A";
    if (email === null) throw new Refused(422, "email is required");
    if (role !== "admin" && role !== "user") throw new Refused(400, "role must be 'admin' or 'user'");
    this.requireWorkspace();
    this.requireWorkspaceAdmin();
    const level = typeof clearance === "string" ? clearance : "A";
    this.grantCap(level);
    // Whether the plan has room for them: control refuses after the closed beta's check, so a
    // 403 stays first. Someone already in the workspace (a role change) takes no more room.
    let room = true;
    if (limit !== null && this.peopleCount() >= limit) {
      const p = await this.person(email);
      room = p !== undefined && this.isMember(p.user_id);
    }
    return { email, role, clearance: level, room };
  }

  // --- What the plan counts (accounts/plan-limits.ts) --------------------------------------

  /** Members, active or invited, the owner included; not those whose account is deleted. */
  private peopleCount(): number {
    return this.sql.exec<{ n: number }>(
      "SELECT count(*) AS n FROM members m LEFT JOIN people p ON p.user_id = m.user_id WHERE p.deleted_at IS NULL",
    ).one().n;
  }

  /** Registered nodes still active, online or not, servers too; a removed one is inactive. */
  private computerCount(): number {
    return this.sql.exec<{ n: number }>("SELECT count(*) AS n FROM nodes WHERE status = 'active'").one().n;
  }

  /** The active computers one person owns. */
  private personalCount(userId: string): number {
    return this.sql.exec<{ n: number }>("SELECT count(*) AS n FROM nodes WHERE status = 'active' AND kind = 'computer' AND owner_user_id = ?", userId).one().n;
  }

  /** The active servers. */
  private serverCount(): number {
    return this.sql.exec<{ n: number }>("SELECT count(*) AS n FROM nodes WHERE status = 'active' AND kind = 'server'").one().n;
  }

  private isMember(userId: string): boolean {
    return this.sql.exec("SELECT 1 FROM members WHERE user_id = ?", userId).toArray().length > 0;
  }

  /** What the workspace holds of what its plan limits. */
  usage(): { people: number; computers: number; servers: number; maxPerPerson: number } {
    const most = this.sql.exec<{ n: number | null }>(
      "SELECT max(n) AS n FROM (SELECT count(*) AS n FROM nodes WHERE status = 'active' AND kind = 'computer' GROUP BY owner_user_id)",
    ).one().n ?? 0;
    return { people: this.peopleCount(), computers: this.computerCount(), servers: this.serverCount(), maxPerPerson: most };
  }

  /**
   * The person `userId` (their account made, their directory row naming this org) becomes a
   * member, or has their role and clearance updated. Their invite link is the one still
   * valid if they have one, else a new one ({@link issueInvite}). `name` is their account's,
   * as control read it (null if it has none). Returns the token, which only the email and the
   * inviting admin see, and when it expires.
   */
  async addPerson(
    person: { userId: string; email: string; name?: string | null; role: "admin" | "user"; clearance: string; activated: boolean },
    limit: number | null = null,
  ): Promise<{ token: string; expiresAt: number }> {
    const sealed = await this.ctx.sealEmail(person.userId, person.email);
    const nameEnc = person.name ? await this.ctx.sealName(person.userId, person.name) : null;
    const bidx = await this.ctx.emailIndex(person.email);
    const now = Date.now();
    this.ctx.transaction(() => {
      // The plan's limit, with the write: only someone new to the workspace takes room (a
      // member already, deleted or not, changes nothing that is counted).
      if (limit !== null && !this.isMember(person.userId) && this.peopleCount() >= limit) throw planLimit("people", limit);
      this.sql.exec(
        "INSERT INTO people (user_id, email_enc, email_bidx, activated, name_enc) VALUES (?, ?, ?, ?, ?)"
        + " ON CONFLICT (user_id) DO UPDATE SET email_enc = excluded.email_enc, email_bidx = excluded.email_bidx, activated = max(people.activated, excluded.activated),"
        + " name_enc = excluded.name_enc",
        person.userId, sealed, bidx, person.activated ? 1 : 0, nameEnc,
      );
      this.sql.exec(
        "INSERT INTO members (user_id, role, clearance, created_at) VALUES (?, ?, ?, ?)"
        + " ON CONFLICT (user_id) DO UPDATE SET role = excluded.role, clearance = excluded.clearance",
        person.userId, person.role, person.clearance, now,
      );
      this.ctx.bumpEpoch();
      this.ctx.audit("security", "workspace_user_added", `Invited ${userToken(person.userId)} at role ${person.role}, clearance ${person.clearance}`, this.caller.userId);
    });
    const { token, expiresAt } = await issueInvite(this.ctx, person.userId, now);
    return { token, expiresAt };
  }

  /**
   * POST /relay/workspace-users/invite-link and /resend-invite: the invite link of a live
   * member who has not accepted yet, for an admin to copy (and, for a resend, to mail again):
   * the one still valid, with its own expiry, or a new one only if none is. 404 for anyone
   * else, 409 once they have accepted.
   */
  async inviteLink(email: string, resend: boolean): Promise<{ userId: string; email: string; token: string; expiresAt: number }> {
    this.requireWorkspace();
    this.requireWorkspaceAdmin();
    const p = await this.livePerson(email);
    if (p === undefined || this.sql.exec("SELECT 1 FROM members WHERE user_id = ?", p.user_id).toArray().length === 0) {
      throw new Refused(404, "That user is not in this workspace.");
    }
    if (p.activated === 1) throw new Refused(409, "That person has already accepted their invite.");
    const invite = await issueInvite(this.ctx, p.user_id);
    // Who and when, never the link: it is a secret, and the audit trail outlives it.
    this.ctx.transaction(() => {
      this.ctx.audit("security", resend ? "workspace_invite_resent" : "workspace_invite_link_copied",
        `${resend ? "Sent the invite link again to" : "Copied the invite link for"} ${userToken(p.user_id)}${invite.minted ? " (a new link: none was valid)" : ""}`,
        this.caller.userId);
    });
    return { userId: p.user_id, email, token: invite.token, expiresAt: invite.expiresAt };
  }

  /** The member's name changed in their account (they changed it, or a provider filled it): the copy here follows. */
  async nameChanged(userId: string, name: string | null): Promise<void> {
    const nameEnc = name === null ? null : await this.ctx.sealName(userId, name);
    this.ctx.transaction(() => {
      this.sql.exec("UPDATE people SET name_enc = ? WHERE user_id = ?", nameEnc, userId);
    });
  }

  /**
   * POST /relay/workspace-users/remove, before the account is touched (delete_user's checks,
   * in its order): the owner can't be deleted this way, the target must be a live member, and
   * the caller must outrank them.
   */
  async checkDelete(email: string): Promise<{ userId: string }> {
    const p = await this.person(email);
    if (p !== undefined && p.user_id === this.ctx.ownerId) throw new Refused(403, "The workspace owner's account cannot be deleted this way.");
    const member = p !== undefined && p.deleted_at === null && this.sql.exec("SELECT 1 FROM members WHERE user_id = ?", p.user_id).toArray().length > 0;
    if (!member) throw new Refused(404, "That user is not in this workspace.");
    if (!canDeleteUser(this.workspace(), this.caller.userId, p.user_id)) {
      throw new Refused(403, "You can only delete accounts of people below you in the workspace hierarchy.");
    }
    return { userId: p.user_id };
  }

  /** The account was marked deleted: hide them, cut their nodes off, and record it. */
  personDeleted(userId: string, at: number, days: number): string[] {
    return this.ctx.transaction(() => {
      this.sql.exec("UPDATE people SET deleted_at = ?, deleted_by_user_id = ?, deleted_with_org = 0 WHERE user_id = ?", at, this.caller.userId, userId);
      this.ctx.bumpEpoch();
      this.ctx.audit("security", "member_account_deleted",
        `${userToken(this.caller.userId)} deleted the account of ${userToken(userId)}. It is kept for ${String(days)} days and then permanently deleted; nothing in the audit log is removed.`,
        this.caller.userId);
      return this.sql.exec<{ id: string }>("SELECT id FROM nodes WHERE owner_user_id = ?", userId).toArray().map((r) => r.id);
    });
  }

  /**
   * POST /relay/workspace-users/restore, before the account is touched (cancel_user_deletion):
   * a pending administrator's deletion, which the owner, a workspace admin or the deleter may cancel.
   */
  async checkRestore(email: string, limit: number | null = null): Promise<{ userId: string }> {
    const p = await this.person(email);
    const pending = p !== undefined && p.deleted_at !== null && p.deleted_by_user_id !== null
      && Date.now() - p.deleted_at <= this.ctx.graceMs
      && this.sql.exec("SELECT 1 FROM members WHERE user_id = ?", p.user_id).toArray().length > 0;
    if (!pending) throw new Refused(404, "There is no pending deletion for that user.");
    if (p.deleted_by_user_id !== this.caller.userId && workspaceRank(this.workspace(), this.caller.userId) < 3) {
      throw new Refused(403, "Only the workspace owner, an admin, or whoever deleted the account can cancel it.");
    }
    // Restored, they count again: refused before their account is touched if there's no room.
    if (limit !== null && this.peopleCount() >= limit) throw planLimit("people", limit);
    return { userId: p.user_id };
  }

  personRestored(userId: string): void {
    this.ctx.transaction(() => {
      this.sql.exec("UPDATE people SET deleted_at = NULL, deleted_by_user_id = NULL, deleted_with_org = 0 WHERE user_id = ?", userId);
      this.ctx.bumpEpoch();
      this.ctx.audit("security", "member_account_deletion_cancelled", `${userToken(this.caller.userId)} cancelled the deletion of ${userToken(userId)}'s account.`, this.caller.userId);
    });
  }

}

/** An invite link is good this long (the server's create_invite_token). */
export const INVITE_TTL_MS = 30 * 24 * 3600 * 1000;

type InviteRow = { token_hash: string; token_enc: string; expires_at: number };

/** What issuing an invite needs of OrgDO. */
export type InviteContext = Pick<AdminContext, "sql" | "orgId" | "transaction" | "sealInvite" | "openInvite">;

/**
 * `userId`'s invite link: the one still valid (unused, unexpired) if there is one, with its
 * own expiry; a new one only if there is none. Never a second valid link. The token is kept
 * sealed at invites.token beside its hash, so the same link can be handed out again until it
 * is used or expires; then the sealed copy goes (the hash stays, to answer "expired").
 */
export async function issueInvite(ctx: InviteContext, userId: string, now = Date.now()): Promise<{ token: string; expiresAt: number; minted: boolean }> {
  const live = (): InviteRow | undefined => ctx.sql.exec<InviteRow>(
    "SELECT token_hash, token_enc, expires_at FROM invites WHERE user_id = ? AND used = 0 AND expires_at > ? AND token_enc IS NOT NULL ORDER BY created_at DESC LIMIT 1",
    userId, now,
  ).toArray()[0];
  const forget = (): void => {
    ctx.sql.exec("UPDATE invites SET token_enc = NULL WHERE user_id = ? AND token_enc IS NOT NULL AND (used = 1 OR expires_at <= ?)", userId, now);
  };
  let row = live();
  if (row === undefined) {
    const token = `${ctx.orgId}.${randomToken()}`;
    const hash = await sha256Hex(token);
    const sealed = await ctx.sealInvite(hash, userId, token);
    row = ctx.transaction(() => {
      // Another call minted one meanwhile: that one stands.
      const raced = live();
      if (raced !== undefined) return raced;
      forget();
      // A live link with no sealed copy can't be handed out again: it goes, never two at once.
      ctx.sql.exec("DELETE FROM invites WHERE user_id = ? AND used = 0 AND expires_at > ? AND token_enc IS NULL", userId, now);
      ctx.sql.exec(
        "INSERT INTO invites (token_hash, user_id, expires_at, used, created_at, token_enc) VALUES (?, ?, ?, 0, ?, ?)",
        hash, userId, now + INVITE_TTL_MS, now, sealed,
      );
      return undefined;
    });
    if (row === undefined) return { token, expiresAt: now + INVITE_TTL_MS, minted: true };
  } else {
    ctx.transaction(forget);
  }
  return { token: await ctx.openInvite(row.token_hash, userId, row.token_enc), expiresAt: row.expires_at, minted: false };
}

function randomToken(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  return btoa(String.fromCharCode(...bytes)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export async function sha256Hex(text: string): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)));
  return Array.from(digest, (b) => b.toString(16).padStart(2, "0")).join("");
}
