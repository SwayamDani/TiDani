// The three plans as the screens show them: prices are US dollars per workspace per month, limits
// are what the cloud enforces. Billing and first-time setup both read this one object.

import type { Plan } from "@tidani/api";

export interface PlanInfo {
  readonly name: string;
  /** Per workspace, per month, as shown; "Contact us" when there is no self-serve price. */
  readonly price: string;
  /** "per workspace, per month", or empty when there is no price to qualify. */
  readonly priceNote: string;
  readonly people: string;
  readonly computers: string;
  /** Computers one person may have; empty when the plan is custom. */
  readonly perPerson: string;
  /** Workspace servers; "0" for none, empty when custom. */
  readonly servers: string;
  /** False when the plan is agreed with us, not picked in the app. */
  readonly selfServe: boolean;
  /** Extra bullets under the limits. */
  readonly features: readonly string[];
}

export const PLAN_ORDER: readonly Plan[] = ["starter", "growth", "enterprise"];

export const SALES_URL = "mailto:support@example.com?subject=TiDani%20Enterprise";

export const PLANS: Readonly<Record<Plan, PlanInfo>> = {
  starter: {
    name: "Starter", price: "$20", priceNote: "per workspace, per month", people: "5", computers: "3", perPerson: "1", servers: "0", selfServe: true,
    features: ["Ask by typing or voice", "Answers with sources", "Google Drive"],
  },
  growth: {
    name: "Growth", price: "$50", priceNote: "per workspace, per month", people: "25", computers: "15", perPerson: "3", servers: "1", selfServe: true,
    features: ["Teams and shared computers", "Access levels", "Usage insight"],
  },
  enterprise: {
    name: "Enterprise", price: "Contact us", priceNote: "", people: "Custom", computers: "Custom", perPerson: "", servers: "", selfServe: false,
    features: ["Everything in Growth", "Custom limits and onboarding"],
  },
};

/** The limits as one line: "5 people, 3 computers" (or "Custom people, custom computers"). */
export const limitsLine = (info: PlanInfo): string =>
  info.selfServe ? `${info.people} people, ${info.computers} computers` : "Custom limits";

/** The limits the cloud reports, when it does. */
export interface LimitsLike {
  people: number | null;
  computers: number | null;
  per_person?: number | null | undefined;
  servers?: number | null | undefined;
}

const plural = (n: number, one: string, many: string) => `${String(n)} ${n === 1 ? one : many}`;

/**
 * The limit bullets for a plan card. The current plan's numbers come from what the cloud
 * reports (`limits`) when it does; the other cards show the public pricing in PLANS.
 */
export function limitBullets(info: PlanInfo, limits?: LimitsLike): readonly string[] {
  if (!info.selfServe) return ["Custom number of people", "Custom number of computers", "Computers per person and servers as agreed"];
  const people = limits?.people === undefined ? Number(info.people) : limits.people;
  const total = limits?.computers === undefined ? Number(info.computers) : limits.computers;
  const per = limits?.per_person === undefined ? Number(info.perPerson) : limits.per_person;
  const servers = limits?.servers === undefined ? Number(info.servers) : limits.servers;
  return [
    people === null ? "As many people as you need" : `Up to ${String(people)} people`,
    total === null ? "As many computers as you need" : `Up to ${String(total)} computers in all`,
    per === null ? "Any number of computers per person" : per === 1 ? "1 computer per person" : `Up to ${String(per)} computers per person`,
    ...(servers === null ? ["Always-on servers, as many as you need"] : servers > 0 ? [plural(servers, "always-on server", "always-on servers")] : []),
  ];
}

/** "3 of 5 people, 1 of 3 computers" and, when servers are in the plan or in use, ", 0 of 1 servers"; empty when the cloud sent no usage or limits. */
export function usageLine(billing: { limits?: LimitsLike | undefined; usage?: { people: number; computers: number; servers?: number } | undefined }): string {
  const { limits, usage } = billing;
  if (limits === undefined || usage === undefined) return "";
  const part = (n: number, max: number | null, word: string) => (max === null ? `${String(n)} ${word}` : `${String(n)} of ${String(max)} ${word}`);
  const servers = usage.servers ?? 0;
  const showServers = (limits.servers !== undefined && limits.servers !== 0) || servers > 0;
  return [
    part(usage.people, limits.people, "people"),
    part(usage.computers, limits.computers, "computers"),
    ...(showServers ? [part(servers, limits.servers ?? null, (limits.servers ?? servers) === 1 ? "server" : "servers")] : []),
  ].join(", ");
}
