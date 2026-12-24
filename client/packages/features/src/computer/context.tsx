// This computer's node, on the desktop: its status as the node agent reports it, and what the
// screens do that the agent can't. Registering needs the person's sign-in, so it happens here:
// the agent hands over the device key's public half, this calls /aligner/register, and the
// agent keeps the answer. When the workspace refuses the computer (`revoked`), it is registered
// again, as itself, at most every half minute; only if that is refused too does the person see it.

import { ApiError } from "@tidani/api";
import type { NodeControls, NodeStatus } from "@tidani/platform";
import { useQuery } from "@tanstack/react-query";
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";

import { useApi, usePlatform } from "../client";
import { reindexStatus } from "../knowledge/local-aligner";
import { Button } from "@tidani/ui";

export interface ThisComputer {
  readonly node: NodeControls;
  /** Null until the agent first answers. */
  readonly status: NodeStatus | null;
  /** Register this computer under `name` (or rename it), as the signed-in person's. */
  register(name: string): Promise<void>;
  /** Why registering it again was refused, when it was. */
  readonly refused: string | null;
  /** Register it again and start, after a refusal. */
  retry(): Promise<void>;
  /** Whether the workspace sees this computer's node as online, from the workspace's own list. */
  readonly presence: Presence;
  /** What to say about it: the agent's state and the workspace's view of it together. */
  readonly described: Described;
}

export type Presence = "online" | "offline" | "unknown";

/** How long a computer that says it is sharing may stay unseen before that is a problem. */
const UNSEEN_AFTER_MS = 20_000;
const PRESENCE_EVERY_MS = 10_000;
/** A sharing program built longer ago than this is the likely reason it can't connect. */
const STALE_BUILD_DAYS = 30;

const MIN_BETWEEN_HEALS_MS = 30_000;

const ComputerContext = createContext<ThisComputer | null>(null);

/** Null on the web, and outside the signed-in screens. */
export function useThisComputer(): ThisComputer | null {
  return useContext(ComputerContext);
}

export function ComputerProvider({ children }: { children: ReactNode }) {
  const { node } = usePlatform();
  if (node === null) return children;
  return <WithNode node={node}>{children}</WithNode>;
}

function WithNode({ node, children }: { node: NodeControls; children: ReactNode }) {
  const api = useApi();
  const [status, setStatus] = useState<NodeStatus | null>(null);
  const [refused, setRefused] = useState<string | null>(null);
  // When it last registered itself again on its own: a computer refused right after would only loop.
  const lastHeal = useRef(0);

  useEffect(() => {
    const live = { on: true };
    void node.status().then((s) => {
      if (live.on) setStatus(s);
    });
    const stop = node.onStatus(setStatus);
    return () => {
      live.on = false;
      stop();
    };
  }, [node]);

  const register = useCallback(async (name: string) => {
    const { publicKey } = await node.identity();
    const registration = await api.computers.register(name, publicKey);
    await node.adopt(registration);
  }, [api, node]);

  const revoked = status?.state === "revoked";
  const name = status?.name ?? null;
  const retry = useCallback(async () => {
    try {
      // Registered under its own name; one never set is the computer's hostname.
      await register(name ?? (await node.identity()).hostname ?? "My computer");
      setRefused(null);
      await node.start();
    } catch (err) {
      setRefused(err instanceof ApiError || err instanceof Error ? err.message : "This computer can't share with your workspace.");
    }
  }, [name, node, register]);

  // Refused by the workspace: register again as itself, and carry on sharing. At most every
  // half minute; after that the person has the Try again button.
  useEffect(() => {
    if (!revoked || Date.now() - lastHeal.current < MIN_BETWEEN_HEALS_MS) return;
    lastHeal.current = Date.now();
    void retry();
  }, [revoked, retry]);

  // Online means the workspace sees it, so ask the workspace, while this window is in use and
  // the agent says it is sharing or about to.
  const trying = status?.state === "sharing" || status?.state === "starting";
  const nodes = useQuery({
    queryKey: ["computer", "presence"],
    queryFn: () => api.computers.list(),
    enabled: trying,
    refetchInterval: PRESENCE_EVERY_MS,
    refetchIntervalInBackground: false,
    staleTime: 0,
    retry: false,
  });
  const presence: Presence = !trying || nodes.data === undefined
    ? "unknown"
    : nodes.data.some((n) => n.owned_by_caller && n.name === name && n.status === "online") ? "online" : "offline";

  // Not seen for a moment is just connecting; not seen for long is a problem.
  const unseen = trying && presence !== "online";
  const [expired, setExpired] = useState(false);
  useEffect(() => {
    if (!unseen) return;
    const timer = setTimeout(() => { setExpired(true); }, UNSEEN_AFTER_MS);
    return () => {
      clearTimeout(timer);
      setExpired(false);
    };
  }, [unseen]);
  const described = describe(status, presence, expired ? UNSEEN_AFTER_MS : 0);

  const value = useMemo(
    () => ({ node, status, register, retry, refused: revoked ? refused : null, presence, described }),
    // `described` changes with the clock, so it is rebuilt each render and compared by what it says.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [node, status, register, retry, refused, revoked, presence, described.short, described.long, described.tone],
  );
  return <ComputerContext value={value}>{children}</ComputerContext>;
}

export interface Described {
  readonly tone: "ok" | "warn" | "err" | "off";
  /** A few words, for the sidebar. */
  readonly short: string;
  /** A sentence, for Settings and the setup. */
  readonly long: string;
}

const outdated = (built: string | null): boolean => {
  if (built === null) return true;
  const at = Date.parse(built);
  return Number.isNaN(at) || Date.now() - at > STALE_BUILD_DAYS * 86_400_000;
};

/**
 * `presence` is the workspace's view, and `waitedMs` how long the agent has been trying: a
 * computer that says it is sharing is Online only once the workspace sees it.
 */
export function describe(status: NodeStatus | null, presence: Presence = "unknown", waitedMs = 0): Described {
  switch (status?.state) {
    case undefined:
      return { tone: "off", short: "Checking…", long: "Checking this computer…" };
    case "not_set_up":
      return { tone: "off", short: "Not set up", long: "This computer isn't sharing anything with your workspace yet." };
    case "stopped":
      return { tone: "off", short: "Stopped", long: "This computer isn't sharing right now." };
    case "starting":
      return { tone: "warn", short: "Starting…", long: "Getting ready to share. The first start can take a few minutes." };
    case "sharing": {
      if (status.problem === null && presence === "online") {
        return status.indexing
          ? { tone: "ok", short: "Reading files…", long: "Online, and reading your files. Answers include them as they're read." }
          : { tone: "ok", short: "Online", long: "Online. Your workspace can use the files this computer shares." };
      }
      if (status.problem === null && waitedMs < UNSEEN_AFTER_MS) {
        return { tone: "warn", short: "Connecting…", long: "Still connecting…" };
      }
      const why = status.problem !== null
        ? status.problem
        : outdated(status.alignerBuilt)
          ? "TiDani's sharing program may be out of date. Update TiDani, then try again."
          : "Still connecting…";
      return { tone: "warn", short: "Not visible", long: `Running, but your workspace can't see it. ${why}` };
    }
    case "revoked":
      return { tone: "err", short: "Not allowed", long: "Your workspace no longer accepts this computer." };
    case "failed":
      return { tone: "err", short: "Failed", long: status.message };
    case "unavailable":
      return { tone: "err", short: "Unavailable", long: `TiDani's sharing service isn't running: ${status.message}` };
  }
}

// --- Telling the person when reading starts and finishes, wherever they are -------------------

const READING_POLL_MS = 1500;
const DONE_SHOWN_MS = 6000;

type Reading = "idle" | "reading" | "done";

/**
 * A banner for the top of the main area: "Reading your files…" when the reader starts (for
 * instance right after a folder is added), then "Done reading your files." for a few seconds.
 * It only asks while the agent says it is sharing, and ignores a first look that finds it idle.
 */
export function ReadingNotice() {
  const computer = useThisComputer();
  const node = computer?.node ?? null;
  const sharing = computer?.status?.state === "sharing";
  const [phase, setPhase] = useState<Reading>("idle");
  const was = useRef<boolean | null>(null);

  useEffect(() => {
    if (node === null || !sharing) {
      was.current = null;
      return;
    }
    const live = { on: true };
    const look = async () => {
      let busy: boolean;
      try {
        busy = (await reindexStatus(node)).running;
      } catch {
        return; // unknown: say nothing either way
      }
      if (!live.on) return;
      const before = was.current;
      was.current = busy;
      if (busy) setPhase("reading");
      else if (before === true) setPhase("done");
    };
    void look();
    const timer = setInterval(() => { void look(); }, READING_POLL_MS);
    return () => {
      live.on = false;
      clearInterval(timer);
    };
  }, [node, sharing]);

  useEffect(() => {
    if (phase !== "done") return;
    const timer = setTimeout(() => { setPhase("idle"); }, DONE_SHOWN_MS);
    return () => { clearTimeout(timer); };
  }, [phase]);

  const shown: Reading = sharing ? phase : "idle";
  if (shown === "idle") return null;
  return (
    <div role="status" className="m-4 flex flex-wrap items-center justify-between gap-3 rounded-md border border-line bg-surface px-4 py-3 md:mx-8">
      <p>
        {shown === "reading"
          ? "Reading your files… Answers will include them as they're read."
          : "Done reading your files."}
      </p>
      {shown === "done" && (
        <Button variant="ghost" onClick={() => { setPhase("idle"); }}>Dismiss</Button>
      )}
    </div>
  );
}
