// The whole app, for apps/web and apps/desktop to mount.

import { RouterProvider } from "@tanstack/react-router";
import { useEffect } from "react";

import { ClientProvider, type Client } from "./client";
import type { AppRouter } from "./router";
import { applyTheme, storedTheme } from "./settings/appearance";

export function App({ client, router }: { client: Client; router: AppRouter }) {
  // The theme chosen in Settings, from the first screen on.
  useEffect(() => {
    applyTheme(storedTheme());
  }, []);
  return (
    <ClientProvider client={client}>
      <RouterProvider router={router} />
    </ClientProvider>
  );
}

/**
 * What to do when the session ends under the person (a refresh was refused): forget what was
 * loaded for them and go to sign-in, coming back here after.
 */
export function signedOutHandler(get: () => { client: Client; router: AppRouter } | null): () => void {
  return () => {
    const app = get();
    if (app === null) return;
    app.client.queries.clear();
    const here = app.router.state.location.href;
    if (app.router.state.location.pathname !== "/sign-in") void app.router.navigate({ to: "/sign-in", search: { next: here } });
  };
}
