// One question's socket to WS /relay/ws (cloud/api/frontend.md, Asking a question), ported
// from app/src/lib/api/questionSocket.ts. Frames mirror BrowserFrame in
// cloud/packages/contracts/src/chat.ts.
//
// On the Durable Objects the server says `hello` first. From then on this:
//   - hands the socket a fresh token before its own expires ({type: "auth"}), or it is closed with 4001;
//   - keeps each frame's `seq` once, so a resumed stream has no repeats;
//   - when the socket drops mid-answer (a deploy, the network, a 4001), reconnects and resumes
//     the question by its `sid` from the last frame it had;
//   - cancels with {type: "cancel"}, since a close now means "maybe back soon".
// A server that never says `hello` gets none of this: a dropped socket is a lost answer.

import { z } from "zod";

import { Source } from "./ask";

export const MAX_PROMPT_CHARS = 16_000;
export const MAX_NODES_PER_QUESTION = 256;

export interface Question {
  readonly prompt: string;
  /** Follow-up searches: slower (up to 5 minutes) and more thorough. */
  readonly deep?: boolean;
  readonly scope?: "all" | "company" | "team";
  /** Only these computers, by name. */
  readonly computers?: readonly string[];
  /** Continue this conversation; a new one when absent. */
  readonly conversationId?: string;
}

const Thinking = z.object({ type: z.literal("thinking_step"), content: z.string() });
const Token = z.object({ type: z.literal("token"), content: z.string() });
const Done = z.object({
  type: z.literal("done"),
  /** In citation order: `[1]` is `sources[0]`. */
  sources: z.array(Source),
  nodes_queried: z.array(z.string()).default([]),
  conversation_id: z.string(),
  /** Only when the question finished while the socket was away: replace what streamed with it. */
  answer: z.string().optional(),
});
const Failed = z.object({ type: z.literal("error"), code: z.string(), message: z.string() });

export const AnswerFrame = z.discriminatedUnion("type", [Thinking, Token, Done, Failed]);
export type AnswerFrame = z.output<typeof AnswerFrame>;
export type DoneFrame = z.output<typeof Done>;

const Control = z.discriminatedUnion("type", [
  z.object({ type: z.literal("hello"), reauth_by: z.number() }),
  z.object({ type: z.literal("reauthed"), reauth_by: z.number() }),
  z.object({ type: z.literal("started"), sid: z.string(), conversation_id: z.string().optional() }),
]);

const Seq = z.object({ seq: z.number().int() });

/** Why an answer could not be finished. */
export type LostReason =
  /** Sign in again. */
  | "signed_out"
  /** The account has no workspace (4004): onboarding or billing. */
  | "no_workspace"
  /** The assistant is not connected (4002): try again shortly. */
  | "unavailable"
  /** The connection went and the question could not be picked up again. */
  | "dropped";

export interface QuestionHandlers {
  /** thinking_step, token, done, error: each once, in order. A done or error is the last. */
  onFrame(frame: AnswerFrame): void;
  /** The conversation the question belongs to, as soon as the server names it. */
  onConversation?(conversationId: string): void;
  onLost(reason: LostReason): void;
}

export interface SocketLike {
  readonly readyState: number;
  onopen: ((event: unknown) => void) | null;
  onmessage: ((event: { data: unknown }) => void) | null;
  onclose: ((event: { code: number; reason?: string }) => void) | null;
  send(data: string): void;
  close(code?: number): void;
}

export interface QuestionSocketOptions {
  /** The API's origin; https becomes wss. */
  readonly baseUrl: string;
  /** The access token to open with: a fresh one when `fresh` (the last was refused). Null when signed out. */
  readonly token: (fresh: boolean) => Promise<string | null>;
  readonly open?: (url: string, protocols: string[]) => SocketLike;
  readonly timers?: Timers;
}

export interface Timers {
  setTimeout(fn: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
  now(): number;
}

const OPEN = 1;
/** Re-authenticate this long before the socket's token expires. */
const REAUTH_EARLY_MS = 60_000;
/** Waits between reconnects after a drop; then the question is given up. */
const RECONNECT_MS = [500, 1_000, 2_000, 4_000, 8_000, 15_000];
// The server refuses a socket by opening it and closing it at once with one of these (and a
// reason): SOCKET_REFUSED in cloud/packages/contracts/src/chat.ts. 4001 later on, mid-answer,
// means the socket's token expired before it was handed a fresh one.
const CLOSE = { normal: 1000, noToken: 4001, unavailable: 4002, badToken: 4003, noWorkspace: 4004 } as const;

const realTimers: Timers = {
  setTimeout: (fn, ms) => globalThis.setTimeout(fn, ms),
  clearTimeout: (handle) => { globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>); },
  now: () => Date.now(),
};

export function questionFrame(q: Question): Record<string, unknown> {
  return {
    prompt: q.prompt,
    deep_mode: q.deep ?? false,
    scope: q.scope ?? "all",
    ...(q.computers === undefined ? {} : { node_filter: q.computers }),
    ...(q.conversationId === undefined ? {} : { conversation_id: q.conversationId }),
  };
}

export class QuestionSocket {
  #ws: SocketLike | null = null;
  #sid: string | null = null;
  #lastSeq = 0;
  #ended = false;
  #reauth: unknown = null;
  #attempt = 0;
  #retriedRefusal = false;
  readonly #url: string;
  readonly #open: (url: string, protocols: string[]) => SocketLike;
  readonly #timers: Timers;

  constructor(private readonly options: QuestionSocketOptions, private readonly handlers: QuestionHandlers) {
    this.#url = `${options.baseUrl.replace(/\/+$/, "").replace(/^http/, "ws")}/relay/ws`;
    this.#open = options.open ?? ((url, protocols) => new WebSocket(url, protocols) as unknown as SocketLike);
    this.#timers = options.timers ?? realTimers;
  }

  /** Open a socket and send the question once it is up. */
  async ask(question: Question): Promise<void> {
    const token = await this.options.token(false).catch(() => null);
    if (this.#ended) return;
    if (token === null) {
      this.#lose("signed_out");
      return;
    }
    this.#connect(token, questionFrame(question));
  }

  /** Stop the answer: the server is told, then the socket closes. It answers no more. */
  cancel(): void {
    if (this.#ended) return;
    const ws = this.#ws;
    if (ws !== null && ws.readyState === OPEN) {
      try {
        ws.send(JSON.stringify({ type: "cancel", ...(this.#sid === null ? {} : { sid: this.#sid }) }));
      } catch {
        // Closing anyway.
      }
    }
    this.#finish();
  }

  /** The first socket sends `prompt` once open; a later one resumes on hello. */
  #connect(token: string, prompt: Record<string, unknown> | null): void {
    const ws = this.#open(this.#url, [token]);
    this.#ws = ws;
    // A refused socket opens and closes at once, before the server says anything.
    let heard = false;
    ws.onopen = () => {
      if (prompt !== null) ws.send(JSON.stringify(prompt));
    };
    ws.onmessage = (event) => {
      heard = true;
      if (ws === this.#ws) this.#receive(ws, event.data, prompt === null);
    };
    ws.onclose = (event) => {
      if (ws !== this.#ws || this.#ended) return;
      this.#ws = null;
      this.#clearReauth();
      this.#closed(event.code, heard, prompt);
    };
  }

  #receive(ws: SocketLike, data: unknown, resuming: boolean): void {
    if (typeof data !== "string") return;
    let raw: unknown;
    try {
      raw = JSON.parse(data);
    } catch {
      return;
    }
    const control = Control.safeParse(raw);
    if (control.success) {
      const frame = control.data;
      if (frame.type === "hello") {
        this.#scheduleReauth(frame.reauth_by);
        if (resuming && this.#sid !== null) ws.send(JSON.stringify({ type: "resume", sid: this.#sid, after: this.#lastSeq }));
      } else if (frame.type === "reauthed") {
        this.#scheduleReauth(frame.reauth_by);
      } else {
        this.#sid = frame.sid;
        this.#attempt = 0;
        if (frame.conversation_id !== undefined) this.handlers.onConversation?.(frame.conversation_id);
      }
      return;
    }
    const seq = Seq.safeParse(raw);
    if (seq.success) {
      if (seq.data.seq <= this.#lastSeq) return;
      this.#lastSeq = seq.data.seq;
    }
    const answer = AnswerFrame.safeParse(raw);
    // Anything else the server sends is not this client's business.
    if (!answer.success) return;
    this.handlers.onFrame(answer.data);
    if (answer.data.type === "done" || answer.data.type === "error") this.#finish();
  }

  #closed(code: number, heard: boolean, prompt: Record<string, unknown> | null): void {
    if (code === CLOSE.noWorkspace) {
      this.#lose("no_workspace");
      return;
    }
    if (code === CLOSE.unavailable) {
      this.#lose("unavailable");
      return;
    }
    // Refused before the question began: no token, a bad one, or no connection at all.
    // Nothing of it ran, so ask again once with a fresh token.
    if (!heard && prompt !== null) {
      if (code === CLOSE.noToken) {
        this.#lose("signed_out");
      } else if (!this.#retriedRefusal) {
        this.#retriedRefusal = true;
        void this.#reconnect(true, prompt, 0);
      } else {
        this.#lose(code === CLOSE.badToken ? "signed_out" : "dropped");
      }
      return;
    }
    // Resumable only once the question has its sid.
    if (this.#sid === null || this.#attempt >= RECONNECT_MS.length) {
      this.#lose("dropped");
      return;
    }
    const wait = RECONNECT_MS[this.#attempt] ?? 1_000;
    this.#attempt += 1;
    void this.#reconnect(code === CLOSE.noToken || code === CLOSE.badToken, null, wait);
  }

  async #reconnect(fresh: boolean, prompt: Record<string, unknown> | null, wait: number): Promise<void> {
    if (wait > 0) await new Promise<void>((resolve) => this.#timers.setTimeout(resolve, wait));
    if (this.#stopped()) return;
    const token = await this.options.token(fresh).catch(() => null);
    if (this.#stopped()) return;
    if (token === null) {
      this.#lose("signed_out");
      return;
    }
    this.#connect(token, prompt);
  }

  #scheduleReauth(reauthBy: number): void {
    this.#clearReauth();
    const wait = Math.max(5_000, reauthBy * 1000 - this.#timers.now() - REAUTH_EARLY_MS);
    this.#reauth = this.#timers.setTimeout(() => {
      void (async () => {
        const token = await this.options.token(true).catch(() => null);
        const ws = this.#ws;
        if (token !== null && ws !== null && ws.readyState === OPEN) ws.send(JSON.stringify({ type: "auth", token }));
      })();
    }, wait);
  }

  #clearReauth(): void {
    if (this.#reauth !== null) this.#timers.clearTimeout(this.#reauth);
    this.#reauth = null;
  }

  /** Read through a call, since a cancel can land while a reconnect awaits. */
  #stopped(): boolean {
    return this.#ended;
  }

  #lose(reason: LostReason): void {
    if (this.#ended) return;
    this.#finish();
    this.handlers.onLost(reason);
  }

  #finish(): void {
    if (this.#ended) return;
    this.#ended = true;
    this.#clearReauth();
    const ws = this.#ws;
    this.#ws = null;
    if (ws !== null && ws.readyState === OPEN) ws.close(CLOSE.normal);
  }
}
