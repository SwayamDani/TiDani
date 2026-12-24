// The billing status query, shared by Billing and the People page's "X of N people" hint.

import { useQuery } from "@tanstack/react-query";

import { isAdmin, useMe } from "../account";
import { useApi } from "../client";

export const billingStatusKey = ["billing", "status"] as const;

/** The people used and allowed, as "3 of 5 people"; empty until known or when the cloud sends no limits. */
export function usePeopleUsage(): string {
  const api = useApi();
  const me = useMe();
  const status = useQuery({ queryKey: billingStatusKey, queryFn: () => api.billing.status(), enabled: isAdmin(me) });
  const { limits, usage } = status.data ?? {};
  if (limits === undefined || usage === undefined) return "";
  return limits.people === null ? `${String(usage.people)} people` : `${String(usage.people)} of ${String(limits.people)} people`;
}
