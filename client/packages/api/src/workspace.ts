// Activity, analytics, billing and Google Drive (cloud/api/frontend.md, Workspace
// administration). Analytics hold counts, outcomes and durations: never a prompt or an answer.

import { z } from "zod";

import type { Http } from "./http";
import { seg } from "./http";

// --- Activity ---------------------------------------------------------------------------

export const LogCategory = z.enum(["security", "query", "system"]);
export type LogCategory = z.output<typeof LogCategory>;

export const LogEvent = z.object({
  id: z.union([z.string(), z.number()]),
  category: LogCategory,
  action: z.string(),
  detail: z.string(),
  actor: z.string().nullable(),
  created_at: z.string(),
});
export type LogEvent = z.output<typeof LogEvent>;

// --- Analytics --------------------------------------------------------------------------

export type Range = "24h" | "7d" | "30d";

export const RecentQuestion = z.object({
  id: z.union([z.string(), z.number()]),
  /** Who asked: an email, or "deleted account". */
  subject: z.string(),
  intent: z.string().nullable(),
  outcome: z.string(),
  successful: z.boolean(),
  duration_ms: z.number().nullable(),
  ts: z.string(),
});
export type RecentQuestion = z.output<typeof RecentQuestion>;

export const Summary = z.object({
  total_queries: z.number(),
  successful: z.number(),
  failed: z.number(),
  avg_duration_ms: z.number().nullable(),
  per_user: z.record(z.string(), z.object({ total: z.number(), successful: z.number(), failed: z.number() })),
  recent: z.array(RecentQuestion),
});
export type Summary = z.output<typeof Summary>;

export const Breakdown = z.object({
  topics: z.array(z.object({ topic: z.string(), count: z.number() })),
  per_node: z.array(z.object({ node: z.string(), queries: z.number() })),
});
export type Breakdown = z.output<typeof Breakdown>;

export const TeamUse = z.object({ name: z.string(), queries: z.number() });
export type TeamUse = z.output<typeof TeamUse>;

export const DayCount = z.object({ day: z.string(), total: z.number(), successful: z.number(), failed: z.number() });
export type DayCount = z.output<typeof DayCount>;

const Cleared = z.object({ cleared: z.literal(true) });

// --- Billing ----------------------------------------------------------------------------

export const Plan = z.enum(["starter", "growth", "enterprise"]);
export type Plan = z.output<typeof Plan>;

/** Stripe test-mode payment (optional; a workspace needs none). Others than the owner see only state and plan. */
export const PaymentState = z.enum(["none", "incomplete", "active", "past_due", "canceled"]);
export type PaymentState = z.output<typeof PaymentState>;
const Payment = z
  .object({
    state: PaymentState.catch("none").default("none"),
    plan: Plan.nullish().transform((p) => p ?? null),
    renews_at: z.number().nullish().transform((n) => n ?? null),
    can_manage: z.boolean().default(false),
    configured: z.boolean().default(false),
  })
  .default({ state: "none", plan: null, renews_at: null, can_manage: false, configured: false });

/** What the plan allows (null = no limit) and, for admins, what the workspace uses. Both optional: older clouds send neither. */
const Limits = z.object({
  people: z.number().nullable(),
  computers: z.number().nullable(),
  /** Computers one person may have; null = no limit; undefined from older clouds. */
  per_person: z.number().nullish(),
  /** Workspace servers allowed; null = no limit; undefined from older clouds. */
  servers: z.number().nullish(),
});
const Usage = z.object({ people: z.number(), computers: z.number(), servers: z.number().default(0) });

export const Billing = z.object({
  status: z.string(),
  plan: Plan.nullable(),
  payment: Payment,
  limits: Limits.nullish().transform((l) => l ?? undefined),
  usage: Usage.nullish().transform((u) => u ?? undefined),
});
export type Billing = z.output<typeof Billing>;

/** Billing calls that change the workspace answer with a new access token that carries it. */
const Subscribed = z.object({ subscription_id: z.string(), token: z.string() });
const PaymentLink = z.object({ url: z.string() });
const Confirmed = z.object({ token: z.string(), plan: Plan });

// --- Google Drive -----------------------------------------------------------------------

export const DriveLink = z.discriminatedUnion("connected", [
  z.object({ connected: z.literal(false) }),
  z.object({ connected: z.literal(true), google_email: z.string(), token_id: z.string() }),
]);
export type DriveLink = z.output<typeof DriveLink>;

export const DriveFile = z.object({
  id: z.string(),
  name: z.string(),
  mimeType: z.string(),
  modifiedTime: z.string().nullish(),
  parents: z.array(z.string()).default([]),
});
export type DriveFile = z.output<typeof DriveFile>;

const DriveStatus = z.union([
  z.object({ status: z.literal("pending") }),
  z.object({ status: z.literal("complete"), token_id: z.string(), google_email: z.string() }),
  z.object({ status: z.literal("complete"), error: z.string().optional(), detail: z.string().optional() }).loose(),
]);
const Added = z.object({ added: z.number() });
const DriveLinkUrl = z.object({ url: z.string() });

export function workspaceApi(http: Http) {
  return {
    /** Newest first; at most 500. A member sees security and system events only. */
    activity: (filter: { category?: LogCategory | "all"; search?: string; limit?: number } = {}) =>
      http.json({ method: "GET", path: "/relay/logs", query: { category: filter.category ?? "all", search: filter.search, limit: filter.limit ?? 100 } }, z.array(LogEvent)),

    summary: (range: Range = "24h") => http.json({ method: "GET", path: "/relay/metrics", query: { range } }, Summary),
    breakdown: (range: Range = "30d") => http.json({ method: "GET", path: "/relay/metrics/breakdown", query: { range } }, Breakdown),
    byTeam: (range: Range = "30d") => http.json({ method: "GET", path: "/relay/metrics/by-team", query: { range } }, z.array(TeamUse)),
    /** One entry per UTC day, oldest first, zero days included (24h gives 2, 7d 8, 30d 31). Admin only. */
    daily: (range: Range = "30d") => http.json({ method: "GET", path: "/relay/metrics/daily", query: { range } }, z.array(DayCount)),
    /** This workspace's analytics only. */
    clearAnalytics: () => http.json({ method: "DELETE", path: "/relay/metrics" }, Cleared).then(() => undefined),
  };
}

export function billingApi(http: Http) {
  return {
    status: () => http.json({ method: "GET", path: "/billing/status" }, Billing),
    /** A new account and its subscription in one: answers with an access token for it. */
    checkout: (email: string, password: string, plan: Plan) =>
      http.json({ method: "POST", path: "/billing/checkout", json: { email, password, plan }, auth: false }, Subscribed),
    subscribe: (plan: Plan) => http.json({ method: "POST", path: "/billing/subscribe", json: { plan } }, Subscribed),
    /** Makes the workspace. 503 while it is still being created: try again shortly. */
    confirm: (subscriptionId: string, companyName: string | null) =>
      http.json({ method: "POST", path: "/billing/confirm", json: { subscription_id: subscriptionId, company_name: companyName } }, Confirmed),
    /** Stripe Checkout (test mode) for a plan: the url to open in a browser. Comes back to /workspace/billing. */
    stripeCheckout: async (plan: Plan) =>
      (await http.json({ method: "POST", path: "/billing/stripe/checkout", json: { plan, return_path: "/workspace/billing" } }, PaymentLink)).url,
    /** Stripe's customer portal: the url to open in a browser. */
    stripePortal: async () => (await http.json({ method: "POST", path: "/billing/stripe/portal" }, PaymentLink)).url,
    changePlan: (plan: Plan) => http.json({ method: "POST", path: "/billing/change-plan", json: { plan } }, Confirmed),
  };
}

export function driveApi(http: Http) {
  const base = "/connectors/gdrive/oauth";
  return {
    link: () => http.json({ method: "GET", path: `${base}/me` }, DriveLink),
    /** The caller's Drive, to pick files from. */
    files: () => http.json({ method: "GET", path: `${base}/files` }, z.array(DriveFile)),
    synced: () => http.json({ method: "GET", path: `${base}/synced` }, z.array(DriveFile.pick({ id: true, name: true, mimeType: true }))),
    add: async (fileIds: readonly string[]) => (await http.json({ method: "POST", path: `${base}/add`, json: { file_ids: fileIds } }, Added)).added,
    removeFile: (fileId: string) => http.empty({ method: "DELETE", path: `${base}/files/${seg(fileId)}` }),
    disconnect: (tokenId: string) => http.empty({ method: "DELETE", path: `${base}/${seg(tokenId)}` }),
    /**
     * Where to send the browser to connect Drive. The cloud takes the access token in this
     * URL today, so it is built only at the moment it is opened (Phase 3 revisits this).
     */
    connectUrl: (accessToken: string, sessionId?: string) =>
      http.url(`${base}/start`, { token: accessToken, session_id: sessionId }),
    /**
     * Where to send the browser to connect Drive: a one-time link (good for five minutes)
     * that holds no token. Prefer this to `connectUrl`.
     */
    connectLink: async (sessionId?: string) =>
      (await http.json({ method: "POST", path: `${base}/link`, json: sessionId === undefined ? {} : { session_id: sessionId } }, DriveLinkUrl)).url,
    /** A desktop Drive connection, once the browser is done with it. */
    connectStatus: (sessionId: string) => http.json({ method: "GET", path: `${base}/status`, query: { session_id: sessionId }, auth: false }, DriveStatus),
  };
}
