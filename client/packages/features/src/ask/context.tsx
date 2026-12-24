// What Ask's layout shares with its pages: the questions being asked, and the composer's
// choices (Deep search, which computers), which carry over from one conversation to the next.

import { useQuery } from "@tanstack/react-query";
import { createContext, useContext, useSyncExternalStore } from "react";

import { useApi } from "../client";
import type { SourcesView } from "./sources";
import { historyKeys, type AskOptions, type AskStore, type Turn } from "./store";

/** The sources drawer, which the layout holds and the conversation fills. */
export interface SourcesPanel {
  /** What the drawer shows, or null when it is closed. */
  readonly view: SourcesView | null;
  readonly open: (view: SourcesView, opener?: HTMLElement | null) => void;
  readonly close: () => void;
}

export interface AskContextValue {
  readonly store: AskStore;
  readonly options: AskOptions;
  readonly setOptions: (options: AskOptions) => void;
  readonly sources: SourcesPanel;
}

export const AskContext = createContext<AskContextValue | null>(null);

export function useAsk(): AskContextValue {
  const ask = useContext(AskContext);
  if (ask === null) throw new Error("useAsk outside the Ask layout");
  return ask;
}

/** This conversation's turns that aren't in its history yet, kept current. */
export function useLiveTurns(conversation: string): readonly Turn[] {
  const { store } = useAsk();
  return useSyncExternalStore(store.subscribe, () => store.live(conversation));
}

export function useConversations() {
  const api = useApi();
  return useQuery({ queryKey: historyKeys.conversations, queryFn: () => api.history.list() });
}

export function useComputers() {
  const api = useApi();
  return useQuery({ queryKey: ["computers"], queryFn: () => api.computers.list() });
}
