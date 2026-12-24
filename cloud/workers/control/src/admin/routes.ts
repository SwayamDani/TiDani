// The admin API's HTTP side in the control Worker: the routes P4.8 moves to OrgDO, as the
// gateway forwards them for an org flagged "orgdo". The gateway has verified the access
// token and names the caller in X-Swarm-* headers it alone sets (control is reachable only
// over its service binding); OrgDO still checks the caller's standing in the org itself.
//
// Bodies are judged as FastAPI judges them: a route taking a dict refuses anything that is
// not a JSON object, a route taking a model refuses a missing or mistyped field, both 422.
// A malformed id in the path is a 404, as the server's InvalidTextRepresentation handler
// makes it.

import { adminPath, isOrgDOChatRoute, isOrgDORoute } from "@swarm/contracts";
import { DAILY_RANGES } from "../rollups.ts";
import type { RetagReport } from "../rules.ts";
import type { AdminRequest, Caller } from "./org-admin.ts";

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

type Body = Record<string, unknown>;
type Build = (params: string[], body: Body) => AdminRequest;
interface Route {
  readonly method: string;
  readonly pattern: RegExp;
  /** Path parameters that are ids (UUID columns on the server): their positions in `params`. */
  readonly ids?: readonly number[];
  /** "none": no body; "dict": any JSON object; a model: the required string fields, and the optional ones. */
  readonly body: "none" | "dict" | "replace" | "entry" | { readonly required: readonly string[]; readonly optional: readonly string[] };
  readonly build: Build;
}

const seg = "([^/]+)";
export const ROUTES: readonly Route[] = [
  { method: "GET", pattern: /^\/relay\/positions$/, body: "none", build: () => ({ op: "positions.list" }) },
  {
    method: "POST", pattern: /^\/relay\/positions$/, body: { required: ["name"], optional: ["description", "above", "below", "level"] },
    build: (_p, body) => ({ op: "positions.create", body }),
  },
  {
    method: "PUT", pattern: new RegExp(`^/relay/positions/${seg}$`), ids: [0], body: { required: ["name"], optional: ["description"] },
    build: ([id], body) => ({ op: "positions.update", id: id ?? "", body }),
  },
  { method: "DELETE", pattern: new RegExp(`^/relay/positions/${seg}$`), ids: [0], body: "none", build: ([id]) => ({ op: "positions.delete", id: id ?? "" }) },
  { method: "POST", pattern: /^\/relay\/teams$/, body: "dict", build: (_p, body) => ({ op: "teams.create", body }) },
  { method: "DELETE", pattern: new RegExp(`^/relay/teams/${seg}$`), ids: [0], body: "none", build: ([teamId]) => ({ op: "teams.delete", teamId: teamId ?? "" }) },
  {
    method: "POST", pattern: new RegExp(`^/relay/teams/${seg}/collaborations$`), ids: [0], body: "dict",
    build: ([teamId], body) => ({ op: "collaborations.add", teamId: teamId ?? "", body }),
  },
  {
    method: "DELETE", pattern: new RegExp(`^/relay/teams/${seg}/collaborations/${seg}$`), ids: [0, 1], body: "none",
    build: ([teamId, sharedWith]) => ({ op: "collaborations.remove", teamId: teamId ?? "", sharedWith: sharedWith ?? "" }),
  },
  {
    method: "PUT", pattern: new RegExp(`^/relay/nodes/${seg}/access$`), body: { required: [], optional: ["scope", "min_clearance"] },
    build: ([node], body) => ({ op: "nodes.access", node: node ?? "", body }),
  },
  { method: "POST", pattern: new RegExp(`^/relay/nodes/${seg}/remove$`), body: "none", build: ([node]) => ({ op: "nodes.remove", node: node ?? "" }) },
  { method: "POST", pattern: new RegExp(`^/relay/nodes/${seg}/restart$`), body: "none", build: ([node]) => ({ op: "nodes.restart", node: node ?? "" }) },
  { method: "GET", pattern: new RegExp(`^/relay/nodes/${seg}/classifications$`), body: "none", build: ([node]) => ({ op: "classifications.list", node: node ?? "" }) },
  {
    method: "PUT", pattern: new RegExp(`^/relay/nodes/${seg}/classifications$`), body: "replace",
    build: ([node], body) => ({
      op: "classifications.replace", node: node ?? "", entries: (body["entries"] ?? []) as Record<string, unknown>[],
      expectedVersion: body["expected_version"] as number,
    }),
  },
  {
    method: "POST", pattern: new RegExp(`^/relay/nodes/${seg}/classifications$`), body: "entry",
    build: ([node], body) => ({ op: "classifications.upsert", node: node ?? "", body }),
  },
  { method: "POST", pattern: new RegExp(`^/relay/nodes/${seg}/classifications/apply$`), body: "none", build: ([node]) => ({ op: "classifications.apply", node: node ?? "" }) },
  {
    method: "GET", pattern: new RegExp(`^/relay/nodes/${seg}/classifications/history$`), body: "none",
    build: ([node], body) => ({ op: "classifications.history", node: node ?? "", path: (body["path"] as string | undefined) ?? null, limit: (body["limit"] as number | undefined) ?? 200 }),
  },
  // P5.5: the dashboards from OrgDO's rollups, for an org whose questions run here.
  { method: "GET", pattern: /^\/relay\/metrics\/breakdown$/, body: "none", build: (_p, body) => ({ op: "metrics.breakdown", range: rangeOf(body) }) },
  { method: "GET", pattern: /^\/relay\/metrics\/by-team$/, body: "none", build: (_p, body) => ({ op: "metrics.byTeam", range: rangeOf(body) }) },
  { method: "GET", pattern: /^\/relay\/metrics\/daily$/, body: "none", build: (_p, body) => ({ op: "metrics.daily", range: rangeOf(body) ?? "30d" }) },
  { method: "DELETE", pattern: /^\/relay\/metrics$/, body: "none", build: () => ({ op: "metrics.clear" }) },
  // P7: people, by email. Adding, removing and restoring cross objects: src/accounts/people.ts.
  { method: "GET", pattern: /^\/relay\/(?:users|workspace-users)$/, body: "none", build: () => ({ op: "users.list" }) },
  { method: "POST", pattern: /^\/relay\/(?:users|workspace-users)\/clearance$/, body: "dict", build: (_p, body) => ({ op: "users.clearance", body }) },
  { method: "GET", pattern: /^\/relay\/(?:users|workspace-users)\/pending-deletions$/, body: "none", build: () => ({ op: "users.pendingDeletions" }) },
  { method: "POST", pattern: new RegExp(`^/relay/users/${seg}/tag$`), body: "dict", build: ([email], body) => ({ op: "users.tag", email: email ?? "", body }) },
  { method: "GET", pattern: new RegExp(`^/relay/users/${seg}/teams$`), body: "none", build: ([email]) => ({ op: "users.teams", email: email ?? "" }) },
  { method: "GET", pattern: /^\/relay\/teams$/, body: "none", build: () => ({ op: "teams.list" }) },
  { method: "GET", pattern: /^\/relay\/teams\/tree$/, body: "none", build: () => ({ op: "teams.tree" }) },
  { method: "GET", pattern: new RegExp(`^/relay/teams/${seg}$`), ids: [0], body: "none", build: ([teamId]) => ({ op: "teams.get", teamId: teamId ?? "" }) },
  { method: "PATCH", pattern: new RegExp(`^/relay/teams/${seg}$`), ids: [0], body: "dict", build: ([teamId], body) => ({ op: "teams.rename", teamId: teamId ?? "", body }) },
  {
    method: "POST", pattern: new RegExp(`^/relay/teams/${seg}/members$`), ids: [0], body: "dict",
    build: ([teamId], body) => ({ op: "members.add", teamId: teamId ?? "", body }),
  },
  {
    method: "DELETE", pattern: new RegExp(`^/relay/teams/${seg}/members/${seg}$`), ids: [0], body: "none",
    build: ([teamId, email]) => ({ op: "members.remove", teamId: teamId ?? "", email: email ?? "" }),
  },
  {
    method: "PATCH", pattern: new RegExp(`^/relay/teams/${seg}/members/${seg}$`), ids: [0], body: "dict",
    build: ([teamId, email], body) => ({ op: "members.update", teamId: teamId ?? "", email: email ?? "", body }),
  },
  {
    method: "POST", pattern: new RegExp(`^/relay/teams/${seg}/nodes$`), ids: [0], body: "dict",
    build: ([teamId], body) => ({ op: "teams.assignNode", teamId: teamId ?? "", body }),
  },
  {
    method: "DELETE", pattern: new RegExp(`^/relay/teams/${seg}/nodes/${seg}$`), ids: [0], body: "none",
    build: ([teamId, node]) => ({ op: "teams.unassignNode", teamId: teamId ?? "", node: node ?? "" }),
  },
  { method: "GET", pattern: /^\/relay\/company$/, body: "none", build: () => ({ op: "company" }) },
  { method: "GET", pattern: /^\/relay\/nodes$/, body: "none", build: () => ({ op: "nodes.list" }) },
  { method: "PUT", pattern: new RegExp(`^/relay/nodes/${seg}/description$`), body: "dict", build: ([node], body) => ({ op: "nodes.describe", node: node ?? "", body }) },
  { method: "GET", pattern: new RegExp(`^/relay/nodes/${seg}/summary$`), body: "none", build: ([node]) => ({ op: "nodes.summary", node: node ?? "" }) },
  { method: "GET", pattern: /^\/relay\/routing$/, body: "none", build: () => ({ op: "routing.get" }) },
  { method: "PUT", pattern: /^\/relay\/routing$/, body: "dict", build: (_p, body) => ({ op: "routing.set", body }) },
  { method: "GET", pattern: /^\/relay\/metrics$/, body: "none", build: (_p, body) => ({ op: "metrics.summary", range: rangeOf(body) }) },
  {
    method: "GET", pattern: /^\/relay\/logs$/, body: "none",
    build: (_p, body) => ({
      op: "logs", category: typeof body["category"] === "string" ? body["category"] : "all",
      search: typeof body["search"] === "string" ? body["search"] : null, limit: typeof body["limit"] === "number" ? body["limit"] : 100,
    }),
  },
  { method: "GET", pattern: new RegExp(`^/relay/users/${seg}/clearance-map$`), body: "none", build: ([email]) => ({ op: "users.clearanceMap", email: email ?? "" }) },
];

function rangeOf(body: Body): string | null {
  return typeof body["range"] === "string" ? body["range"] : null;
}

/** Whether `method` `path` is one served from OrgDO: the lists the gateway forwards by. */
export function isAdminRoute(method: string, path: string): boolean {
  return isOrgDORoute(method, path) || isOrgDOChatRoute(method, path);
}

const unprocessable = (loc: string[], msg: string, type: string): Response =>
  Response.json({ detail: [{ loc, msg, type }] }, { status: 422 });

/** ClassificationEntry: path a string; level a string or null; path_kind a string; line_start, line_end ints. */
function entryRefusal(e: Body, at: string[]): Response | null {
  if (!("path" in e)) return unprocessable([...at, "path"], "Field required", "missing");
  if (typeof e["path"] !== "string") return unprocessable([...at, "path"], "Input should be a valid string", "string_type");
  if (e["level"] !== undefined && e["level"] !== null && typeof e["level"] !== "string") return unprocessable([...at, "level"], "Input should be a valid string", "string_type");
  if (e["path_kind"] !== undefined && typeof e["path_kind"] !== "string") return unprocessable([...at, "path_kind"], "Input should be a valid string", "string_type");
  for (const k of ["line_start", "line_end"]) {
    const v = e[k];
    if (v !== undefined && !(typeof v === "number" && Number.isInteger(v))) return unprocessable([...at, k], "Input should be a valid integer", "int_type");
  }
  return null;
}

/** What a node's own call asks of its rules: the list, the version, or its status report. */
export type NodeRulesOp =
  | { op: "list" } | { op: "version" }
  | { op: "unmatched"; version: number; unmatched: string[]; retag: RetagReport | null };

const isCount = (v: unknown): v is number => typeof v === "number" && Number.isInteger(v) && v >= 0;

/** The status report's optional `retag`: its progress, or the refusal. Its error's text is dropped. */
function retagOf(raw: unknown): RetagReport | null | Response {
  if (raw === undefined || raw === null) return null;
  if (typeof raw !== "object" || Array.isArray(raw)) return unprocessable(["body", "retag"], "Input should be a valid dictionary", "model_type");
  const r = raw as Body;
  if (typeof r["in_progress"] !== "boolean") return unprocessable(["body", "retag", "in_progress"], "Input should be a valid boolean", "bool_type");
  for (const k of ["done", "total", "target_version"]) {
    if (!isCount(r[k])) return unprocessable(["body", "retag", k], "Input should be a valid integer", "int_type");
  }
  const error = r["last_error"] ?? null;
  if (error !== null && typeof error !== "string") return unprocessable(["body", "retag", "last_error"], "Input should be a valid string", "string_type");
  return {
    in_progress: r["in_progress"], done: r["done"] as number, total: r["total"] as number,
    target_version: r["target_version"] as number, failed: error !== null,
  };
}

/**
 * A node's own pull (/aligner/classifications*): the org and the node's name from its
 * verified node token, the operation, or the refusal.
 */
export async function parseNodeRules(request: Request): Promise<{ orgId: string; nodeName: string; op: NodeRulesOp } | Response> {
  const url = new URL(request.url);
  const orgId = (request.headers.get("X-Swarm-Org") ?? "").toLowerCase();
  const nodeName = request.headers.get("X-Swarm-Node-Name") ?? "";
  if (!UUID.test(orgId) || nodeName === "") return Response.json({ detail: "Node token required" }, { status: 403 });
  if (url.pathname.endsWith("/version")) return { orgId, nodeName, op: { op: "version" } };
  if (!url.pathname.endsWith("/status")) return { orgId, nodeName, op: { op: "list" } };
  let body: unknown;
  try {
    body = JSON.parse(await request.text());
  } catch {
    return unprocessable(["body"], "JSON decode error", "json_invalid");
  }
  const b = (typeof body === "object" && body !== null && !Array.isArray(body) ? body : {}) as Body;
  const version = b["version"];
  if (typeof version !== "number" || !Number.isInteger(version) || version < 0) return unprocessable(["body", "version"], "Input should be a valid integer", "int_type");
  const unmatched = b["unmatched"] ?? [];
  if (!Array.isArray(unmatched) || unmatched.length > 1000
    || unmatched.some((p) => typeof p !== "string" || p.length < 1 || p.length > 4096)) {
    return unprocessable(["body", "unmatched"], "Input should be a list of 1 to 4096 character strings, at most 1000", "list_type");
  }
  const retag = retagOf(b["retag"]);
  if (retag instanceof Response) return retag;
  return { orgId, nodeName, op: { op: "unmatched", version, unmatched: unmatched as string[], retag } };
}

/** The caller and the request, or the response that refuses it. */
/** The server's answer to a caller in no workspace (or a suspended one), route by route. */
function noWorkspace(method: string, path: string): Response {
  if (path === "/relay/logs") return Response.json([]);
  if (path === "/relay/nodes") return Response.json({ detail: "No orchestrator registered" }, { status: 404 });
  if (method === "GET" && /^\/relay\/(users|workspace-users)(\/pending-deletions)?$/.test(path)) {
    return Response.json({ detail: "No orchestrator registered for this account" }, { status: 404 });
  }
  if ((method === "GET" || method === "PATCH") && /^\/relay\/teams\/[^/]+$/.test(path) && path !== "/relay/teams/tree") {
    return Response.json({ detail: "Team not found" }, { status: 404 });
  }
  return Response.json({ detail: "No workspace for this account" }, { status: 404 });
}

export async function parseAdmin(request: Request): Promise<{ caller: Caller; orgId: string; admin: AdminRequest } | Response> {
  const url = new URL(request.url);
  url.pathname = adminPath(url.pathname);
  const route = ROUTES.find((r) => r.method === request.method && r.pattern.test(url.pathname));
  if (route === undefined) return Response.json({ detail: "Not Found" }, { status: 404 });
  const caller = { userId: request.headers.get("X-Swarm-User") ?? "", email: request.headers.get("X-Swarm-Email") ?? "" };
  const orgId = request.headers.get("X-Swarm-Org") ?? "";
  if (caller.userId === "") return Response.json({ detail: "Authorization header missing" }, { status: 401 });
  if (!UUID.test(orgId)) return noWorkspace(request.method, url.pathname);

  let params: string[];
  try {
    params = (route.pattern.exec(url.pathname)?.slice(1) ?? []).map((p) => decodeURIComponent(p));
  } catch {
    return Response.json({ detail: "Not Found" }, { status: 404 });
  }
  if ((route.ids ?? []).some((i) => !UUID.test(params[i] ?? ""))) return Response.json({ detail: "Not found" }, { status: 404 });

  let body: Body = {};
  // The history's query parameters, as FastAPI reads them: path a string, limit 1..1000.
  if (route.method === "GET" && url.pathname.endsWith("/classifications/history")) {
    const limit = url.searchParams.get("limit");
    const n = limit === null ? 200 : /^\s*[+-]?\d+\s*$/.test(limit) ? Number.parseInt(limit, 10) : Number.NaN;
    if (Number.isNaN(n)) return unprocessable(["query", "limit"], "Input should be a valid integer", "int_parsing");
    if (n < 1) return unprocessable(["query", "limit"], "Input should be greater than or equal to 1", "greater_than_equal");
    if (n > 1000) return unprocessable(["query", "limit"], "Input should be less than or equal to 1000", "less_than_equal");
    body = { limit: n, ...(url.searchParams.has("path") ? { path: url.searchParams.get("path") } : {}) };
  }
  // The metrics' range, a query parameter defaulting to 30d (24h for the summary).
  if (route.method !== "DELETE" && url.pathname.startsWith("/relay/metrics/")) body = { range: url.searchParams.get("range") ?? "30d" };
  if (route.method === "GET" && url.pathname === "/relay/metrics") body = { range: url.searchParams.get("range") ?? "24h" };
  // The daily chart takes only its three ranges, as a Literal does.
  if (url.pathname === "/relay/metrics/daily" && !(DAILY_RANGES as readonly string[]).includes(String(body["range"]))) {
    return unprocessable(["query", "range"], "Input should be '24h', '7d' or '30d'", "literal_error");
  }
  // The activity log's query parameters, as FastAPI reads them: limit 1..500.
  if (url.pathname === "/relay/logs") {
    const limit = url.searchParams.get("limit");
    const n = limit === null ? 100 : /^\s*[+-]?\d+\s*$/.test(limit) ? Number.parseInt(limit, 10) : Number.NaN;
    if (Number.isNaN(n)) return unprocessable(["query", "limit"], "Input should be a valid integer", "int_parsing");
    if (n < 1) return unprocessable(["query", "limit"], "Input should be greater than or equal to 1", "greater_than_equal");
    if (n > 500) return unprocessable(["query", "limit"], "Input should be less than or equal to 500", "less_than_equal");
    body = { limit: n, category: url.searchParams.get("category") ?? "all", ...(url.searchParams.has("search") ? { search: url.searchParams.get("search") } : {}) };
  }
  if (route.body !== "none") {
    let parsed: unknown;
    try {
      parsed = JSON.parse(await request.text());
    } catch {
      return unprocessable(["body"], "JSON decode error", "json_invalid");
    }
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
      return unprocessable(["body"], "Input should be a valid dictionary", "dict_type");
    }
    body = parsed as Body;
    // An edit names the rules' version it was made against: it is saved only if they are still at it.
    if (route.body === "entry" || route.body === "replace") {
      const v = body["expected_version"];
      if (v === undefined) return unprocessable(["body", "expected_version"], "Field required", "missing");
      if (!isCount(v)) return unprocessable(["body", "expected_version"], "Input should be a valid integer", "int_type");
    }
    if (route.body === "entry") {
      const refused = entryRefusal(body, ["body"]);
      if (refused !== null) return refused;
    } else if (route.body === "replace") {
      const entries = body["entries"] ?? [];
      if (!Array.isArray(entries)) return unprocessable(["body", "entries"], "Input should be a valid list", "list_type");
      for (const [i, e] of entries.entries()) {
        if (typeof e !== "object" || e === null || Array.isArray(e)) return unprocessable(["body", "entries", String(i)], "Input should be a valid dictionary", "model_type");
        const refused = entryRefusal(e as Body, ["body", "entries", String(i)]);
        if (refused !== null) return refused;
      }
    } else if (route.body !== "dict") {
      for (const field of route.body.required) {
        if (!(field in body)) return unprocessable(["body", field], "Field required", "missing");
      }
      for (const field of [...route.body.required, ...route.body.optional]) {
        const v = body[field];
        if (v !== undefined && v !== null && typeof v !== "string") return unprocessable(["body", field], "Input should be a valid string", "string_type");
        if (v === null && route.body.required.includes(field)) return unprocessable(["body", field], "Input should be a valid string", "string_type");
      }
    }
  }
  return { caller, orgId: orgId.toLowerCase(), admin: route.build(params, body) };
}
