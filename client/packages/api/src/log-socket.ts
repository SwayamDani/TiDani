// A computer's live log: WS /relay/nodes/{name}/logs (cloud/api/frontend.md, Node logs).
// One-way. Its owner, an admin of a team that holds it, or a workspace admin may watch.

import { z } from "zod";

import type { SocketLike, Timers } from "./question-socket";

const Line = z.object({ type: z.literal("log_line"), line: z.string(), phase: z.string().optional() });
const Failed = z.object({ type: z.literal("error"), code: z.string(), message: z.string() });

export interface LogHandlers {
  onLine(line: string, phase?: string): void;
  /** The computer is offline, or the watch was refused. The socket has closed. */
  onError(code: string, message: string): void;
}

export interface LogSocketOptions {
  readonly baseUrl: string;
  readonly token: () => Promise<string | null>;
  readonly open?: (url: string, protocols: string[]) => SocketLike;
  readonly timers?: Timers;
}

/** A watcher that fell more than 1,000 lines behind: reconnect. */
const BEHIND = 1013;
const REFUSED: Readonly<Record<number, string>> = { 4001: "signed_out", 4003: "not_allowed", 4004: "no_workspace" };

/** Watch `computer`'s log until the returned function is called. */
export function watchLog(computer: string, options: LogSocketOptions, handlers: LogHandlers): () => void {
  const url = `${options.baseUrl.replace(/\/+$/, "").replace(/^http/, "ws")}/relay/nodes/${encodeURIComponent(computer)}/logs`;
  const open = options.open ?? ((u, p) => new WebSocket(u, p) as unknown as SocketLike);
  const wait = (fn: () => void, ms: number) => (options.timers === undefined ? globalThis.setTimeout(fn, ms) : options.timers.setTimeout(fn, ms));
  let stopped = false;
  let ws: SocketLike | null = null;

  const connect = async () => {
    const token = await options.token().catch(() => null);
    if (stopped) return;
    if (token === null) {
      handlers.onError("signed_out", "Your session has ended. Sign in again.");
      return;
    }
    const socket = open(url, [token]);
    ws = socket;
    socket.onmessage = (event) => {
      if (stopped || typeof event.data !== "string") return;
      let raw: unknown;
      try {
        raw = JSON.parse(event.data);
      } catch {
        return;
      }
      const line = Line.safeParse(raw);
      if (line.success) {
        handlers.onLine(line.data.line, line.data.phase);
        return;
      }
      const failed = Failed.safeParse(raw);
      if (failed.success) handlers.onError(failed.data.code, failed.data.message);
    };
    socket.onclose = (event) => {
      if (stopped || socket !== ws) return;
      ws = null;
      if (event.code === BEHIND) {
        wait(() => void connect(), 500);
        return;
      }
      // Refused with its reason (cloud's SOCKET_REFUSED).
      const refused = REFUSED[event.code];
      if (refused !== undefined) handlers.onError(refused, event.reason !== undefined && event.reason !== "" ? event.reason : "You can't watch this computer.");
    };
  };

  void connect();
  return () => {
    stopped = true;
    ws?.close(1000);
    ws = null;
  };
}
