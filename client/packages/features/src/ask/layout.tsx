// Ask, around its two addresses (/ask for a new conversation, /ask/$conversationId): a calm chat
// in the middle, and the sources drawer on the right, which stays closed until an answer's
// "Sources" row or a citation opens it. Where the window is wide enough the drawer sits in the
// page beside the chat; where it isn't it is a sheet over it. The conversations live in the app's
// sidebar (shell/app-shell.tsx). This holds the questions being asked, so a new conversation's
// answer keeps streaming as the page moves to its own address.

import { useQueryClient } from "@tanstack/react-query";
import { Outlet, useRouter } from "@tanstack/react-router";
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";

import { useClient } from "../client";
import { useMediaQuery } from "../ui-state";
import { AskContext, type AskContextValue, type SourcesPanel } from "./context";
import { SidePanel } from "./panels";
import { SourcesBody, type SourcesView } from "./sources";
import { AskStore, type AskOptions } from "./store";

/** Sources sit in the page from here. */
const DOCK_SOURCES = "(min-width: 1280px)";

export function AskLayout() {
  const { api } = useClient();
  const queries = useQueryClient();
  const router = useRouter();
  const [options, setOptions] = useState<AskOptions>({ deep: false });

  const [store] = useState(
    () =>
      AskStore.for(api, queries, {
        // Only if the person is still on the new conversation's page.
        onStarted: (id) => {
          if (router.state.location.pathname.replace(/\/+$/, "") === "/ask") void router.navigate({ to: "/ask/$conversationId", params: { conversationId: id }, replace: true });
        },
        onNoWorkspace: () => {
          void queries.invalidateQueries({ queryKey: ["me"] });
          void router.navigate({ to: "/welcome" });
        },
      }),
  );
  useEffect(() => () => { store.close(); }, [store]);

  // Sources: opened for one answer at a time.
  const dockedSources = useMediaQuery(DOCK_SOURCES);
  const [view, setView] = useState<SourcesView | null>(null);
  const opener = useRef<HTMLElement | null>(null);
  const openSources = useCallback((next: SourcesView, from?: HTMLElement | null) => {
    opener.current = from ?? null;
    setView(next);
  }, []);
  const closeSources = useCallback(() => { setView(null); }, []);
  const sources = useMemo<SourcesPanel>(() => ({ view, open: openSources, close: closeSources }), [view, openSources, closeSources]);

  const value = useMemo<AskContextValue>(() => ({ store, options, setOptions, sources }), [store, options, sources]);
  const sourcesId = useId();
  const sourcesHeading = useId();

  return (
    <AskContext value={value}>
      <div className="flex min-h-0 min-w-0 grow">
        <div className="flex min-w-0 grow flex-col">
          <Outlet />
        </div>
        <SidePanel
          side="right"
          id={sourcesId}
          label="Sources"
          open={view !== null}
          onOpenChange={(next) => { if (!next) closeSources(); }}
          docked={dockedSources}
          width="w-98"
          inner="w-95"
          returnTo={() => opener.current}
        >
          <SourcesBody view={view} onClose={closeSources} headingId={sourcesHeading} />
        </SidePanel>
      </div>
    </AskContext>
  );
}
