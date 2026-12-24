// Computers (the cloud calls them nodes), their access rules, and this computer's
// registration (cloud/api/frontend.md, Nodes and status; Workspace administration).

import { z } from "zod";

import { ApiError } from "./errors";
import type { Http } from "./http";
import { seg } from "./http";

export const Scope = z.enum(["company", "team"]);
export type Scope = z.output<typeof Scope>;

export const Computer = z.object({
  name: z.string(),
  status: z.enum(["online", "offline"]),
  /** Who may use it: the whole workspace, or the teams it is in. */
  scope: Scope,
  /** The lowest level a person needs to use it at all. */
  min_clearance: z.string(),
  owned_by_caller: z.boolean(),
  /** The computer's own id; absent from a cloud that predates it. */
  node_id: z.string().nullable().default(null),
  /** A person's computer, or a server a workspace admin enrolled. */
  kind: z.enum(["computer", "server"]).default("computer"),
  /** Whose it is (their name or email), when the cloud says. */
  owner: z.string().nullable().default(null),
  /** Optional words added to what the computer says of itself. */
  description: z.string().default(""),
  /** What the computer reads from. The cloud sends an empty list today. */
  sources: z.array(z.unknown()).default([]),
  /** How strong the computer is. The cloud sends 0 today. */
  compute_score: z.number().default(0),
});
export type Computer = z.output<typeof Computer>;

export const Holdings = z.object({
  node_name: z.string(),
  description: z.string().default(""),
  /** Counts by file type, only of what the caller may read there. */
  files: z.record(z.string(), z.number()),
});
export type Holdings = z.output<typeof Holdings>;

export const RoutingMode = z.enum(["off", "shadow", "on"]);
export type RoutingMode = z.output<typeof RoutingMode>;

/** Question routing: the setting, and how the shadow gate stands (GET/PUT /relay/routing). */
export const Routing = z.object({
  mode: RoutingMode,
  /** Whether routing is actually choosing computers now: `on` is live from the first question, until it switches itself off for low recall. */
  live: z.boolean(),
  /** How many computers have a profile to be matched on. */
  profiled: z.number(),
  /** Shadow questions compared so far. */
  sessions: z.number(),
  /** Share (0 to 1) of the computers that really answered that routing would have picked; null before any answer. */
  recall: z.number().nullable(),
  /** How settled routing is (0 to 1): it asks a wider set of computers while this is low. */
  warmth: z.number().min(0).max(1),
  /** Share (0 to 1) of questions it checks by asking everyone anyway. */
  auditShare: z.number().min(0).max(1),
});
export type Routing = z.output<typeof Routing>;

/** A one-time key for enrolling a workspace server (POST /relay/server-nodes/enroll-key, admin only). */
export const ServerKey = z.object({ key: z.string(), expires_at: z.string() });
export type ServerKey = z.output<typeof ServerKey>;

export const Health = z.object({ connected: z.boolean(), plan: z.string() });
export type Health = z.output<typeof Health>;

const Company = z.object({ name: z.string() });
const Access = z.object({ node_name: z.string(), scope: Scope, min_clearance: z.string() });
const Described = z.object({ node_name: z.string(), description: z.string() });
const Removed = z.object({ success: z.literal(true), notified: z.boolean() });
const Done = z.object({ success: z.literal(true) });

/** What `register` hands back for the node agent to run with. */
export const Registration = z.object({
  node_id: z.string(),
  node_name: z.string(),
}).loose();
export type Registration = z.output<typeof Registration>;

// --- Access rules: who may read a file, or some of its lines -----------------------------

export const Rule = z.object({
  path: z.string(),
  path_kind: z.string(),
  line_start: z.number(),
  line_end: z.number(),
  level: z.string(),
  /** An email, or "deleted account". */
  updated_by: z.string(),
  updated_at: z.string().nullable(),
});
export type Rule = z.output<typeof Rule>;

/** How far the computer has got in re-tagging its files for the latest rules. */
export const Retag = z.object({
  in_progress: z.boolean().default(false),
  done: z.number().default(0),
  total: z.number().default(0),
  target_version: z.number().nullable().default(null),
  failed: z.boolean().default(false),
});
export type Retag = z.output<typeof Retag>;

/** What the computer has actually put into effect, as it last reported. */
export const AppliedRules = z.object({
  /** The rules version it applied; null when it never reported one. */
  version: z.number().nullable().default(null),
  /** When it reported (ms since epoch). */
  reported_at: z.number().nullable().default(null),
  retag: Retag.nullable().default(null),
});
export type AppliedRules = z.output<typeof AppliedRules>;

export const Rules = z.object({
  version: z.number(),
  applied: AppliedRules.default({ version: null, reported_at: null, retag: null }),
  entries: z.array(Rule),
  /** Rule paths that matched no file on the computer when it last looked. */
  unmatched: z.array(z.string()).default([]),
});
export type Rules = z.output<typeof Rules>;

/** Whether the computer reported this rule as matching no file (so it protects nothing). */
export function isUnmatched(rule: Pick<Rule, "path" | "path_kind">, unmatched: readonly string[] | undefined): boolean {
  if (unmatched === undefined || unmatched.length === 0) return false;
  const key = rule.path.replace(/\\/g, "/");
  const folder = `${key.replace(/\/+$/, "")}/`;
  return unmatched.includes(rule.path_kind === "prefix" ? folder : key);
}

export const RuleChange = z.object({
  id: z.number(),
  path: z.string(),
  line_start: z.number(),
  line_end: z.number(),
  action: z.string(),
  old_level: z.string().nullable(),
  new_level: z.string().nullable(),
  version: z.number(),
  actor: z.string(),
  created_at: z.string().nullable(),
});
export type RuleChange = z.output<typeof RuleChange>;

/** The answer to "apply the rules now". */
export const ApplyAnswer = z.union([
  z.object({ pushed: z.literal(true) }).loose(),
  z.object({ pushed: z.literal(false), reason: z.string().default("offline") }).loose(),
]);
export type ApplyAnswer = z.output<typeof ApplyAnswer>;

const RuleHistory = z.object({ history: z.array(RuleChange) });

export interface RuleInput {
  readonly path: string;
  /** "prefix" is a folder and everything under it. The cloud refuses anything else. */
  readonly path_kind?: "file" | "prefix";
  readonly line_start?: number;
  readonly line_end?: number;
  /** null removes the rule. */
  readonly level: string | null;
  /** The rules version these were read at. If someone has changed the rules since, nothing is saved (409). */
  readonly expected_version: number;
}

/**
 * The current rules a stale save was refused with (409 `{detail, current}`), or null when the
 * error is anything else. Show them in place of the list the person was looking at.
 */
export function staleRules(error: unknown): Rules | null {
  if (!(error instanceof ApiError) || error.status !== 409 || typeof error.body !== "object" || error.body === null) return null;
  const parsed = Rules.safeParse((error.body as Record<string, unknown>)["current"]);
  return parsed.success ? parsed.data : null;
}

export function computersApi(http: Http) {
  const node = (name: string) => `/relay/nodes/${seg(name)}`;
  return {
    /** Whether questions can be answered now. 503 (thrown) when the assistant is down. */
    health: () => http.json({ method: "GET", path: "/relay/health" }, Health),
    company: async () => (await http.json({ method: "GET", path: "/relay/company" }, Company)).name,

    list: () => http.json({ method: "GET", path: "/relay/nodes" }, z.array(Computer)),
    holdings: (name: string) => http.json({ method: "GET", path: `${node(name)}/summary` }, Holdings),

    describe: (name: string, description: string) =>
      http.json({ method: "PUT", path: `${node(name)}/description`, json: { description } }, Described),
    setAccess: (name: string, access: { scope?: Scope; min_clearance?: string }) =>
      http.json({ method: "PUT", path: `${node(name)}/access`, json: access }, Access),
    /** Takes it off the workspace; it can no longer connect. */
    remove: (name: string) => http.json({ method: "POST", path: `${node(name)}/remove` }, Removed),
    /** Fails with 503 when it isn't connected. Watch it come back with a log socket. */
    restart: (name: string) => http.json({ method: "POST", path: `${node(name)}/restart` }, Done).then(() => undefined),

    /** Admin only. Refused with 409 `plan_limit` when the plan allows no (more) servers. */
    createServerKey: () => http.json({ method: "POST", path: "/relay/server-nodes/enroll-key", json: {} }, ServerKey),

    /** Workspace admins only. */
    routing: () => http.json({ method: "GET", path: "/relay/routing" }, Routing),
    /** Answers with the routing as it now stands. Workspace admins only. */
    setRouting: (mode: RoutingMode) => http.json({ method: "PUT", path: "/relay/routing", json: { mode } }, Routing),

    rules: (name: string) => http.json({ method: "GET", path: `${node(name)}/classifications` }, Rules),
    setRule: (name: string, rule: RuleInput) => http.json({ method: "POST", path: `${node(name)}/classifications`, json: rule }, Rules),
    replaceRules: (name: string, entries: readonly Omit<RuleInput, "expected_version">[], expectedVersion: number) =>
      http.json({ method: "PUT", path: `${node(name)}/classifications`, json: { entries, expected_version: expectedVersion } }, Rules),
    applyRules: (name: string) => http.json({ method: "POST", path: `${node(name)}/classifications/apply` }, ApplyAnswer),
    ruleHistory: async (name: string, filter: { path?: string; limit?: number } = {}) =>
      (await http.json({ method: "GET", path: `${node(name)}/classifications/history`, query: filter }, RuleHistory)).history,

    /** Desktop only: make (or update) the caller's own computer, with its device key. */
    register: (nodeName: string, devicePublicKey: string) =>
      http.json({ method: "POST", path: "/aligner/register", json: { node_name: nodeName, device_public_key: devicePublicKey } }, Registration),
  };
}
