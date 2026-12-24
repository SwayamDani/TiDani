// What each plan allows, per workspace and per person: the one place the limits are written
// down. They are advertised (Starter $20 and Growth $50 a month per workspace, USD; Enterprise
// by arrangement), so they are enforced where people and computers are added, inside the
// org's own OrgDO:
//
//   people      the workspace's members, active or still invited (pending), the owner
//               included; someone whose account is deleted (pending its purge) is not counted
//   computers   the workspace's registered nodes that are active, online or offline, servers
//               too; a removed one is not counted
//   perPerson   the active computers (kind 'computer') one person owns; Starter 1, Growth 3
//   servers     the active workspace-owned nodes (kind 'server', admin-enrolled, owned by no
//               person, so never part of anyone's perPerson); Starter 0 (they need Growth),
//               Growth 1. A server enrollment key not yet used or expired holds a place too
//
// null is unlimited. A workspace already over a limit keeps working: it only can't add more.

export const PLANS = ["starter", "growth", "enterprise"] as const;
export type Plan = (typeof PLANS)[number];

export interface PlanLimits {
  readonly people: number | null;
  readonly computers: number | null;
  readonly perPerson: number | null;
  readonly servers: number | null;
}

export const PLAN_LIMITS: Readonly<Record<Plan, PlanLimits>> = {
  starter: { people: 5, computers: 3, perPerson: 1, servers: 0 },
  growth: { people: 25, computers: 15, perPerson: 3, servers: 1 },
  enterprise: { people: null, computers: null, perPerson: null, servers: null },
};

/** The plans a workspace owner can pick themselves; Enterprise is arranged with us. */
export const SELF_SERVE_PLANS: readonly Plan[] = ["starter", "growth"];

const UNLIMITED: PlanLimits = { people: null, computers: null, perPerson: null, servers: null };

/** A plan's limits. No plan, or one we don't know, has none: a workspace we set up by hand. */
export function limitsOf(plan: string | null | undefined): PlanLimits {
  return plan != null && Object.hasOwn(PLAN_LIMITS, plan) ? PLAN_LIMITS[plan as Plan] : UNLIMITED;
}

export const PLAN_LIMIT_CODE = "plan_limit";
export const CONTACT_SALES_CODE = "contact_sales";
export const CONTACT_SALES = "Enterprise is arranged with us: contact us.";

export type LimitKind = "people" | "computers" | "per_person" | "servers";

/** The refusal's words, for a limit of `n`. */
export function planLimitDetail(kind: LimitKind, n: number): string {
  switch (kind) {
    case "people": return `Your plan allows up to ${String(n)} people. Remove someone or change your plan.`;
    case "computers": return `Your plan allows up to ${String(n)} computers. Remove one or change your plan.`;
    case "per_person":
      return n === 1
        ? "Your plan allows 1 computer per person. Remove your other computer or change your plan."
        : `Your plan allows ${String(n)} computers per person. Remove one of your computers or change your plan.`;
    case "servers":
      return n === 0
        ? "Your plan does not include servers: servers need the Growth plan. Change your plan to add one."
        : `Your plan allows up to ${String(n)} ${n === 1 ? "server" : "servers"}. Remove one or change your plan.`;
  }
}

/** 409 {detail, code: "plan_limit"}. */
export function planLimitRefusal(kind: LimitKind, n: number): Response {
  return Response.json({ detail: planLimitDetail(kind, n), code: PLAN_LIMIT_CODE }, { status: 409 });
}

/** 409 {detail, code: "contact_sales"}: Enterprise is never self-serve. */
export function contactSales(): Response {
  return Response.json({ detail: CONTACT_SALES, code: CONTACT_SALES_CODE }, { status: 409 });
}

export interface Usage {
  readonly people: number;
  readonly computers: number;
  readonly servers: number;
  /** The most active computers any one person owns (checked on a plan change, not shown). */
  readonly maxPerPerson?: number;
}

/** What the workspace has beyond `limits`, the first of people, computers, servers, then computers per person; null if within them. */
export function overLimits(usage: Usage, limits: PlanLimits): { kind: LimitKind; n: number } | null {
  if (limits.people !== null && usage.people > limits.people) return { kind: "people", n: limits.people };
  if (limits.computers !== null && usage.computers > limits.computers) return { kind: "computers", n: limits.computers };
  if (limits.servers !== null && usage.servers > limits.servers) return { kind: "servers", n: limits.servers };
  if (limits.perPerson !== null && (usage.maxPerPerson ?? 0) > limits.perPerson) return { kind: "per_person", n: limits.perPerson };
  return null;
}

/** The limits of the plan workspace `orgId` is on (the directory's org_index.plan). */
export async function workspaceLimits(env: Env, orgId: string): Promise<PlanLimits> {
  const row = await env.DIRECTORY.prepare("SELECT plan FROM org_index WHERE org_id = ?").bind(orgId).first<{ plan: string | null }>();
  return limitsOf(row?.plan);
}
