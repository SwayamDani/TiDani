// People and teams (cloud/api/frontend.md, Workspace administration). Shapes from
// cloud/workers/control/src/admin/org-admin.ts.

import { z } from "zod";

import { WorkspaceRole } from "./auth";
import type { Http } from "./http";
import { seg } from "./http";

export const Person = z.object({
  email: z.string(),
  /** What they go by; null until they or an admin gave one. */
  name: z.string().nullable().default(null),
  role: WorkspaceRole,
  /** Their baseline level, before any team raises it. */
  clearance: z.string(),
  /** "pending" until they accept their invite. */
  status: z.enum(["pending", "active", "inactive"]),
});
export type Person = z.output<typeof Person>;

export const PendingRemoval = z.object({
  email: z.string(),
  deleted_at: z.string(),
  /** When the account is gone for good, unless restored first. */
  purge_at: z.string(),
  deleted_by: z.string().nullable(),
});
export type PendingRemoval = z.output<typeof PendingRemoval>;

/** What a person can read, computer by computer, with their teams counted. */
export const Reach = z.object({
  email: z.string(),
  nodes: z.array(z.object({ node_name: z.string(), clearance: z.string(), scope: z.string() })),
  /** Computers whose minimum level is above theirs. */
  denied: z.array(z.object({ node_name: z.string(), reason: z.string() })).default([]),
});
export type Reach = z.output<typeof Reach>;

/** member and lead may only ask; a manager adds and removes members; an admin runs the team and its sub-teams. */
export const TeamRole = z.enum(["member", "lead", "manager", "admin"]);
export type TeamRole = z.output<typeof TeamRole>;

export const Member = z.object({ email: z.string(), name: z.string().nullable().default(null), role: TeamRole, clearance: z.string() });
export type Member = z.output<typeof Member>;

export const Team = z.object({
  id: z.string(),
  name: z.string(),
  /** What the team works on: questions are routed by it. */
  description: z.string().default(""),
  /** Fixed once the team exists. */
  parent_team_id: z.string().nullable(),
  level: z.string().nullable(),
  members: z.array(Member),
  /** Computer names. */
  nodes: z.array(z.string()),
});
export type Team = z.output<typeof Team>;

export const Sharing = z.object({
  /** The team this one shares with. */
  team_id: z.string(),
  name: z.string(),
  /** The highest level the other team reaches through this. */
  max_clearance: z.string(),
});
export type Sharing = z.output<typeof Sharing>;

export interface TeamNode {
  readonly id: string;
  readonly name: string;
  readonly description: string;
  readonly parent_team_id: string | null;
  readonly level: string | null;
  readonly members: readonly Member[];
  readonly collaborates_with: readonly Sharing[];
  readonly children: readonly TeamNode[];
}

export const TeamNode: z.ZodType<TeamNode> = z.lazy(() => z.object({
  id: z.string(),
  name: z.string(),
  description: z.string().default(""),
  parent_team_id: z.string().nullable(),
  level: z.string().nullable(),
  members: z.array(Member),
  collaborates_with: z.array(Sharing),
  children: z.array(TeamNode),
}));

export const PersonTeam = z.object({
  id: z.string(),
  name: z.string(),
  parent_team_id: z.string().nullable(),
  role: TeamRole,
  clearance: z.string(),
});
export type PersonTeam = z.output<typeof PersonTeam>;

/** A link that lets one pending person join. Treat it like a password: show it, never store it. */
export const InviteLink = z.object({ invite_url: z.string(), expires_at: z.string() })
  .transform((l) => ({ inviteUrl: l.invite_url, expiresAt: l.expires_at }));
export type InviteLink = z.output<typeof InviteLink>;

const Added = z.object({
  email: z.string(),
  invite_url: z.string().nullish(),
  expires_at: z.string().nullish(),
}).loose().transform((a) => ({ email: a.email, inviteUrl: a.invite_url ?? null, expiresAt: a.expires_at ?? null }));
export type Added = z.output<typeof Added>;

const Ok = z.object({ success: z.literal(true) }).loose();
const TeamDeleted = z.object({ deleted: z.string() });
const SharingAdded = z.object({ team_id: z.string(), shared_with_team_id: z.string(), max_clearance: z.string() });
const SharingRemoved = z.object({ deleted: z.literal(true) });

export function peopleApi(http: Http) {
  const people = "/relay/workspace-users";
  return {
    list: () => http.json({ method: "GET", path: people }, z.array(Person)),
    /** Invites them by email. A pending person comes back with their invite link (null if they are already in). */
    add: (email: string, role: WorkspaceRole, clearance: string, name?: string) =>
      http.json({ method: "POST", path: `${people}/add`, json: { email, role, clearance, ...(name === undefined || name === "" ? {} : { name }) } }, Added),
    /** A fresh link for a pending person, without sending an email. */
    inviteLink: (email: string) => http.json({ method: "POST", path: `${people}/invite-link`, json: { email } }, InviteLink),
    /** Sends the invite email again, and returns the link too. */
    resendInvite: (email: string) => http.json({ method: "POST", path: `${people}/resend-invite`, json: { email } }, InviteLink),
    update: (email: string, change: { role?: WorkspaceRole; clearance?: string }) =>
      http.json({ method: "POST", path: `${people}/clearance`, json: { email, ...change } }, Ok).then(() => undefined),
    /** Signs them out and schedules their account's deletion; {@link restore} undoes it within the grace period. */
    remove: (email: string) => http.json({ method: "POST", path: `${people}/remove`, json: { email } }, Ok).then(() => undefined),
    restore: (email: string) => http.json({ method: "POST", path: `${people}/restore`, json: { email } }, Ok).then(() => undefined),
    pendingRemovals: () => http.json({ method: "GET", path: `${people}/pending-deletions` }, z.array(PendingRemoval)),
    teamsOf: (email: string) => http.json({ method: "GET", path: `/relay/users/${seg(email)}/teams` }, z.array(PersonTeam)),
    reach: (email: string) => http.json({ method: "GET", path: `/relay/users/${seg(email)}/clearance-map` }, Reach),
  };
}

export function teamsApi(http: Http) {
  const team = (id: string) => `/relay/teams/${seg(id)}`;
  return {
    list: () => http.json({ method: "GET", path: "/relay/teams" }, z.array(Team)),
    /** The whole company for an admin; otherwise the caller's own teams and what is under them. */
    tree: () => http.json({ method: "GET", path: "/relay/teams/tree" }, z.array(TeamNode)),
    get: (id: string) => http.json({ method: "GET", path: team(id) }, Team),
    create: (name: string, description: string, parentId: string | null) =>
      http.json({ method: "POST", path: "/relay/teams", json: { name, description, parent_team_id: parentId } }, Team),
    /** Send only what changes: a name in the body is logged as a rename. */
    update: (id: string, change: { name?: string; description?: string }) =>
      http.json({ method: "PATCH", path: team(id), json: change }, Team),
    /** Its sub-teams go with it. */
    remove: (id: string) => http.json({ method: "DELETE", path: team(id) }, TeamDeleted).then(() => undefined),

    addMember: (id: string, email: string, role: TeamRole, clearance?: string) =>
      http.json({ method: "POST", path: `${team(id)}/members`, json: { email, role, ...(clearance === undefined ? {} : { clearance }) } }, Team),
    /** Their level in this team, and with `role`, their role (a team admin's call). */
    updateMember: (id: string, email: string, change: { clearance: string; role?: TeamRole }) =>
      http.json({ method: "PATCH", path: `${team(id)}/members/${seg(email)}`, json: change }, Team),
    removeMember: (id: string, email: string) => http.json({ method: "DELETE", path: `${team(id)}/members/${seg(email)}` }, Team),

    addComputer: (id: string, nodeName: string) => http.json({ method: "POST", path: `${team(id)}/nodes`, json: { node_name: nodeName } }, Team),
    removeComputer: (id: string, nodeName: string) => http.json({ method: "DELETE", path: `${team(id)}/nodes/${seg(nodeName)}` }, Team),

    /** Let another team's people use this team's computers, up to `maxClearance`. */
    share: (id: string, withTeamId: string, maxClearance: string) =>
      http.json({ method: "POST", path: `${team(id)}/collaborations`, json: { shared_with_team_id: withTeamId, max_clearance: maxClearance } }, SharingAdded),
    unshare: (id: string, withTeamId: string) =>
      http.json({ method: "DELETE", path: `${team(id)}/collaborations/${seg(withTeamId)}` }, SharingRemoved).then(() => undefined),
  };
}
