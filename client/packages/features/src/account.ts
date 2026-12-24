// Who is signed in, from GET /auth/me, cached under one key for every screen.

import type { Api, Me } from "@tidani/api";
import { queryOptions, useSuspenseQuery } from "@tanstack/react-query";

import { useApi } from "./client";

export const meQuery = (api: Api) => queryOptions({ queryKey: ["me"], queryFn: () => api.auth.me(), staleTime: 60_000 });

/** The signed-in person. Only under the signed-in routes, which load it first. */
export function useMe(): Me {
  return useSuspenseQuery(meQuery(useApi())).data;
}

/** Workspace admins (and the owner) see Workspace. */
export const isAdmin = (me: Me): boolean => me.role === "admin" || me.is_owner;
