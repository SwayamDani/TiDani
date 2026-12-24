// What differs between the website and the desktop app, behind one interface. Screens ask
// `platform.node` for this computer's controls: it is null on the web, so they don't render
// there. Everything else is the same on both.

import type { Session, SignInTokens } from "@tidani/api";

/**
 * This computer's own node, run by the node agent (node/crates/agent/README.md). Desktop only.
 * Registering it is the screens' job: they hold the sign-in, the agent never does.
 */
export interface NodeControls {
  status(): Promise<NodeStatus>;
  /** Every change, while subscribed. */
  onStatus(listener: (status: NodeStatus) => void): () => void;
  /** The device key's public half for /aligner/register, and the computer's own name to suggest. */
  identity(): Promise<{ readonly publicKey: string; readonly hostname: string | null }>;
  /** Keep what /aligner/register answered: this computer's identity from now on. */
  adopt(registration: unknown): Promise<void>;
  start(): Promise<void>;
  stop(): Promise<void>;
  /** Folders or files chosen with the system's own picker; nothing is shared yet. */
  pick(kind: "folders" | "files"): Promise<readonly string[]>;
  /** Share `path`. Refused when it overlaps something already shared. */
  addSource(path: string): Promise<string>;
  removeSource(path: string): Promise<void>;
  sources(): Promise<readonly string[]>;
  /** Keep sharing after the app's window closes (on by default). */
  setKeepSharing(on: boolean): Promise<void>;
  /** Start sharing whenever TiDani opens (once this computer is set up). */
  setStartWithApp(on: boolean): Promise<void>;
  /** Whether the sharing program starts when this computer does. */
  autostart(): Promise<boolean>;
  setAutostart(on: boolean): Promise<void>;
  /** Show the sharing program's log file in the system's file viewer. Development builds only: absent otherwise. */
  openLog?: () => Promise<void>;
  /** One of the aligner's management routes (reindex, .swarmignore, the file tree, Drive sync). */
  aligner(method: "GET" | "POST" | "PUT", path: string, body?: unknown): Promise<AlignerAnswer>;
}

export type NodeState =
  | { readonly state: "not_set_up" }
  | { readonly state: "stopped" }
  | { readonly state: "starting" }
  | {
      readonly state: "sharing";
      /** Reading what's shared for the first time, or again. */
      readonly indexing: boolean;
      /** Why the workspace can't reach it, in words to show as they are. */
      readonly problem: string | null;
    }
  /** The workspace refused this computer: register it again, or sign in again. */
  | { readonly state: "revoked" }
  | { readonly state: "failed"; readonly message: string }
  /** The node agent isn't running and couldn't be started. */
  | { readonly state: "unavailable"; readonly message: string };

export type NodeStatus = NodeState & {
  /** This computer's name in the workspace, once registered. */
  readonly name: string | null;
  /** Asked to share, and not asked to stop. */
  readonly wanted: boolean;
  readonly keepSharing: boolean;
  /** Start sharing whenever TiDani opens. */
  readonly startWithApp: boolean;
  /** Where the sharing program is installed, and when it was built (RFC 3339); null when unknown. */
  readonly alignerPath: string | null;
  readonly alignerBuilt: string | null;
};

export interface AlignerAnswer {
  readonly status: number;
  readonly body: unknown;
}

export interface Platform {
  readonly kind: "web" | "desktop";
  /** The API's origin for this build. */
  readonly apiUrl: string;
  readonly session: Session & {
    /** Pick up a session kept from before (the website's cookie, the desktop's keychain). */
    restore(): Promise<boolean>;
    signIn(tokens: SignInTokens): Promise<void>;
    signOut(): Promise<void>;
  };
  /** This computer's node; null on the web. */
  readonly node: NodeControls | null;
  /** The https hosts an answer may link to; any other link shows as plain text. */
  readonly linkHosts: readonly string[];
  /** Open a link in the system browser (desktop) or a new tab (web). */
  openExternal(url: string): void;
}
