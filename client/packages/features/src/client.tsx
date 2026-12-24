// What every screen reaches for: the platform, the API over its session, and the query
// cache that holds what the API answered.

import { ApiError, createApi, type Api } from "@tidani/api";
import type { Platform } from "@tidani/platform";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createContext, useContext, type ReactNode } from "react";

export interface Client {
  readonly platform: Platform;
  readonly api: Api;
  readonly queries: QueryClient;
}

/** Retry only what might work a second time: offline, rate limited, the server's own trouble. */
function retry(failures: number, err: unknown): boolean {
  return failures < 2 && err instanceof ApiError && err.retryable;
}

export function createClient(platform: Platform): Client {
  const api = createApi({ baseUrl: platform.apiUrl, client: platform.kind }, platform.session);
  const queries = new QueryClient({
    defaultOptions: {
      queries: { retry, staleTime: 30_000, refetchOnWindowFocus: true },
      mutations: { retry: false },
    },
  });
  return { platform, api, queries };
}

const ClientContext = createContext<Client | null>(null);

export function ClientProvider({ client, children }: { client: Client; children: ReactNode }) {
  return (
    <ClientContext value={client}>
      <QueryClientProvider client={client.queries}>{children}</QueryClientProvider>
    </ClientContext>
  );
}

export function useClient(): Client {
  const client = useContext(ClientContext);
  if (client === null) throw new Error("useClient outside ClientProvider");
  return client;
}

export const useApi = (): Api => useClient().api;
export const usePlatform = (): Platform => useClient().platform;
