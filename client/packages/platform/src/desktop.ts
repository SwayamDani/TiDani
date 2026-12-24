// The desktop app's platform, over the bridge its preload script exposes (apps/desktop). The
// renderer holds no tokens: Electron's main process keeps them, encrypted, and is the only
// one that refreshes them, since a refresh token works once. It also talks to the node agent.

import type { SignInTokens } from "@tidani/api";

import type { NodeControls, Platform } from "./index";

/** What apps/desktop's preload puts on `window.tidani`. */
export interface DesktopBridge {
  readonly apiUrl: string;
  readonly linkHosts: readonly string[];
  readonly session: {
    access(): Promise<string | null>;
    renew(stale: string): Promise<string | null>;
    /** Whether a kept session was found. */
    restore(): Promise<boolean>;
    /** The desktop always gets a refresh token; without one nothing is kept. */
    signIn(tokens: SignInTokens): Promise<void>;
    signOut(): Promise<void>;
    /** Main refreshed and was refused: signed out, in every window. */
    onSignedOut(listener: () => void): () => void;
  };
  readonly node: NodeControls;
  /** A development build (not packaged): developer tools such as the log button are offered. */
  readonly dev: boolean;
  /** https only: anything else is refused by main. */
  openExternal(url: string): void;
}

/** The node controls without the developer-only ones. */
function production(node: NodeControls): NodeControls {
  const rest = { ...node };
  delete rest.openLog;
  return rest;
}

export function desktopPlatform(bridge: DesktopBridge, onSignedOut: () => void): Platform {
  bridge.session.onSignedOut(onSignedOut);
  return {
    kind: "desktop",
    apiUrl: bridge.apiUrl,
    session: {
      access: () => bridge.session.access(),
      renew: (stale) => bridge.session.renew(stale),
      restore: () => bridge.session.restore(),
      signIn: (tokens) => bridge.session.signIn(tokens),
      signOut: () => bridge.session.signOut(),
    },
    node: bridge.dev ? bridge.node : production(bridge.node),
    linkHosts: bridge.linkHosts,
    openExternal: (url) => {
      bridge.openExternal(url);
    },
  };
}
