// The admin routes an org on OrgDO has served by the control Worker (implementation plan P4.8);
// the gateway forwards these, and only these, for an org flagged "orgdo". From P7 they include
// the ones that read or return another person's email (OrgDO keeps members' emails sealed).

export interface OrgDORoute {
  readonly method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  readonly pattern: RegExp;
}

const seg = "([^/]+)";

export const ORGDO_ROUTES: readonly OrgDORoute[] = [
  // P8: the routing setting, and a node's optional description and what it holds.
  { method: "GET", pattern: /^\/relay\/routing$/ },
  { method: "PUT", pattern: /^\/relay\/routing$/ },
  { method: "PUT", pattern: /^\/relay\/nodes\/[^/]+\/description$/ },
  { method: "GET", pattern: /^\/relay\/nodes\/[^/]+\/summary$/ },
  { method: "GET", pattern: /^\/relay\/positions$/ },
  { method: "POST", pattern: /^\/relay\/positions$/ },
  { method: "PUT", pattern: new RegExp(`^/relay/positions/${seg}$`) },
  { method: "DELETE", pattern: new RegExp(`^/relay/positions/${seg}$`) },
  { method: "POST", pattern: /^\/relay\/teams$/ },
  { method: "DELETE", pattern: new RegExp(`^/relay/teams/${seg}$`) },
  { method: "POST", pattern: new RegExp(`^/relay/teams/${seg}/collaborations$`) },
  { method: "DELETE", pattern: new RegExp(`^/relay/teams/${seg}/collaborations/${seg}$`) },
  { method: "PUT", pattern: new RegExp(`^/relay/nodes/${seg}/access$`) },
  { method: "POST", pattern: new RegExp(`^/relay/nodes/${seg}/remove$`) },
  { method: "POST", pattern: new RegExp(`^/relay/nodes/${seg}/restart$`) },
  { method: "GET", pattern: new RegExp(`^/relay/nodes/${seg}/classifications$`) },
  { method: "PUT", pattern: new RegExp(`^/relay/nodes/${seg}/classifications$`) },
  { method: "POST", pattern: new RegExp(`^/relay/nodes/${seg}/classifications$`) },
  { method: "GET", pattern: new RegExp(`^/relay/nodes/${seg}/classifications/history$`) },
  { method: "POST", pattern: new RegExp(`^/relay/nodes/${seg}/classifications/apply$`) },
  // P7: people, by email.
  { method: "GET", pattern: /^\/relay\/(users|workspace-users)$/ },
  { method: "POST", pattern: /^\/relay\/(users|workspace-users)\/(add|remove|restore|clearance)$/ },
  // An admin's copy of a pending person's invite link: a fresh one, mailed again or not.
  { method: "POST", pattern: /^\/relay\/workspace-users\/(invite-link|resend-invite)$/ },
  { method: "GET", pattern: /^\/relay\/(users|workspace-users)\/pending-deletions$/ },
  { method: "POST", pattern: new RegExp(`^/relay/users/${seg}/tag$`) },
  { method: "GET", pattern: new RegExp(`^/relay/users/${seg}/teams$`) },
  { method: "GET", pattern: /^\/relay\/teams$/ },
  { method: "GET", pattern: /^\/relay\/teams\/tree$/ },
  { method: "GET", pattern: new RegExp(`^/relay/teams/${seg}$`) },
  { method: "PATCH", pattern: new RegExp(`^/relay/teams/${seg}$`) },
  { method: "POST", pattern: new RegExp(`^/relay/teams/${seg}/members$`) },
  { method: "DELETE", pattern: new RegExp(`^/relay/teams/${seg}/members/${seg}$`) },
  { method: "PATCH", pattern: new RegExp(`^/relay/teams/${seg}/members/${seg}$`) },
  { method: "POST", pattern: new RegExp(`^/relay/teams/${seg}/nodes$`) },
  { method: "DELETE", pattern: new RegExp(`^/relay/teams/${seg}/nodes/${seg}$`) },
  { method: "GET", pattern: /^\/relay\/company$/ },
  { method: "GET", pattern: /^\/relay\/nodes$/ },
  { method: "GET", pattern: /^\/relay\/metrics$/ },
  { method: "GET", pattern: /^\/relay\/logs$/ },
  { method: "GET", pattern: new RegExp(`^/relay/users/${seg}/clearance-map$`) },
];

/**
 * The server mounted its classification router at /aligner as well as /relay (the desktop
 * app calls the /aligner spellings): the same routes, under the other prefix.
 */
export function adminPath(path: string): string {
  return path.replace(/^\/aligner\/(nodes|users)\//, "/relay/$1/");
}

/** A node's own pulls of its rules, with its node token: served by its NodeDO for an org on OrgDO. */
export const ORGDO_NODE_ROUTES: readonly OrgDORoute[] = [
  { method: "GET", pattern: /^\/(aligner|relay)\/classifications$/ },
  { method: "GET", pattern: /^\/(aligner|relay)\/classifications\/version$/ },
  { method: "POST", pattern: /^\/(aligner|relay)\/classifications\/status$/ },
];

/** Whether `method` `path` is one of {@link ORGDO_NODE_ROUTES}. */
export function isOrgDONodeRoute(method: string, path: string): boolean {
  return ORGDO_NODE_ROUTES.some((r) => r.method === method && r.pattern.test(path));
}

/** Whether `method` `path` is one of {@link ORGDO_ROUTES}. */
export function isOrgDORoute(method: string, path: string): boolean {
  const p = adminPath(path);
  return ORGDO_ROUTES.some((r) => r.method === method && r.pattern.test(p));
}

/**
 * P5: what an org whose questions run on UserDO and QueryDO has served by its people's
 * UserDOs: the browser's question socket and their own history. Health is answered by the
 * control Worker itself (the orchestrator is reached per question, not held open).
 */
export const USERDO_ROUTES: readonly OrgDORoute[] = [
  { method: "GET", pattern: /^\/relay\/ws$/ },
  { method: "GET", pattern: /^\/relay\/health$/ },
  { method: "GET", pattern: /^\/relay\/history\/conversations$/ },
  { method: "POST", pattern: /^\/relay\/history\/conversations$/ },
  { method: "PATCH", pattern: new RegExp(`^/relay/history/conversations/${seg}$`) },
  { method: "DELETE", pattern: new RegExp(`^/relay/history/conversations/${seg}$`) },
  { method: "GET", pattern: /^\/relay\/history\/messages$/ },
];

/**
 * P5.5: the admin dashboards an org whose questions run on the Durable Objects has served by
 * OrgDO, from its hourly rollups (the events never reach the server). The summary that
 * names people by email (GET /relay/metrics) stays on the server until P7.
 */
export const ORGDO_CHAT_ROUTES: readonly OrgDORoute[] = [
  { method: "GET", pattern: /^\/relay\/metrics\/breakdown$/ },
  { method: "GET", pattern: /^\/relay\/metrics\/by-team$/ },
  // Questions per UTC day, every day of the range listed (zeros too).
  { method: "GET", pattern: /^\/relay\/metrics\/daily$/ },
  { method: "DELETE", pattern: /^\/relay\/metrics$/ },
];

/** Whether `method` `path` is one of {@link ORGDO_CHAT_ROUTES}. */
export function isOrgDOChatRoute(method: string, path: string): boolean {
  return ORGDO_CHAT_ROUTES.some((r) => r.method === method && r.pattern.test(path));
}

/** Whether `method` `path` is one of {@link USERDO_ROUTES}. */
export function isUserDORoute(method: string, path: string): boolean {
  return USERDO_ROUTES.some((r) => r.method === method && r.pattern.test(path));
}
