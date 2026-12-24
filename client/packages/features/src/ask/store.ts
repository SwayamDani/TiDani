// The questions being asked on this page. A finished answer goes into the history query's cache
// (where the conversation's earlier turns are), so the conversation reads the same whether it
// was just asked or loaded; the store holds only the question in flight, or one that failed or
// was stopped, which the server doesn't keep. One store serves /ask and /ask/$conversationId, so
// a new conversation's question survives the move to its own address, made once it's done.

import type { AnswerFrame, Api, LostReason, Message, Question, QuestionHandlers, Source } from "@tidani/api";
import type { QueryClient } from "@tanstack/react-query";

/** A question and its answer, as the page shows it. */
export interface Turn {
  readonly key: string;
  readonly question: string;
  readonly answer: string;
  /** The latest progress step ("Searching: …"), until the answer begins. */
  readonly step: string | null;
  /** Every progress step so far, oldest first (absent on turns kept before this existed). */
  readonly steps?: readonly string[];
  /** Known once the answer is done: `[n]` is sources[n - 1]. */
  readonly sources: readonly Source[] | null;
  readonly status: "asking" | "streaming" | "done" | "failed" | "stopped";
  /** Why it failed, to show as is. */
  readonly problem: string | null;
  /** What to send again to retry it. */
  readonly retry: AskOptions | null;
}

export interface AskOptions {
  readonly deep: boolean;
  readonly computers?: readonly string[];
}

/** Where a page's questions go: a conversation's id, or NEW for one not started yet. */
export const NEW = "new";

export const historyKeys = {
  conversations: ["history", "conversations"] as const,
  messages: (id: string) => ["history", "messages", id] as const,
};

/** A conversation's stored turns, question then answer. */
export function turnsOf(messages: readonly Message[]): Turn[] {
  const turns: Turn[] = [];
  const sorted = [...messages].sort((a, b) => a.seq - b.seq);
  for (let i = 0; i < sorted.length; i++) {
    const m = sorted[i];
    if (m?.role !== "user") continue;
    const reply = sorted[i + 1]?.role === "assistant" ? sorted[i + 1] : undefined;
    if (reply !== undefined) i++;
    turns.push({
      key: m.id,
      question: m.content,
      answer: reply?.content ?? "",
      step: null,
      sources: reply?.metadata.sources ?? [],
      status: "done",
      problem: null,
      retry: null,
    });
  }
  return turns;
}

const LOST: Record<LostReason, string> = {
  signed_out: "You've been signed out. Sign in again to ask.",
  no_workspace: "This account isn't in a workspace any more.",
  unavailable: "The assistant isn't connected right now. Try again shortly.",
  dropped: "The connection dropped before the answer finished. Try again.",
};

/** Error codes worth a Try again (cloud/api/frontend.md, Errors). */
const RETRYABLE = new Set(["deadline_exceeded", "llm_unavailable", "relay_disconnected", "backpressure", "node_offline", "no_nodes"]);

interface Running {
  readonly cancel: () => void;
}

export interface AskStoreOptions {
  readonly question: (handlers: QuestionHandlers) => { ask(q: Question): Promise<void>; cancel(): void };
  readonly queries: QueryClient;
  /** A new conversation has its id: move the page to it. */
  readonly onStarted?: (conversationId: string) => void;
  /** The account has no workspace any more. */
  readonly onNoWorkspace?: () => void;
}

export class AskStore {
  #live = new Map<string, Turn[]>();
  #running = new Map<string, Running>();
  #answered = new Map<string, readonly string[]>();
  #listeners = new Set<() => void>();
  #n = 0;

  constructor(private readonly options: AskStoreOptions) {}

  static for(api: Api, queries: QueryClient, events: Pick<AskStoreOptions, "onStarted" | "onNoWorkspace"> = {}): AskStore {
    return new AskStore({ question: (handlers) => api.question(handlers), queries, ...events });
  }

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => { this.#listeners.delete(listener); };
  };

  /** This conversation's turns not (yet) in its history: the one in flight, or one that failed. */
  live(conversation: string): readonly Turn[] {
    return this.#live.get(conversation) ?? EMPTY;
  }

  /** The computers that answered a turn asked on this page; history doesn't keep them. */
  answeredBy(turn: string): readonly string[] {
    return this.#answered.get(turn) ?? [];
  }

  busy(conversation: string): boolean {
    return this.#running.has(conversation);
  }

  /** Ask in this conversation. A question still answering is stopped first. */
  ask(conversation: string, prompt: string, options: AskOptions): void {
    this.#running.get(conversation)?.cancel();
    const key = `live-${String(++this.#n)}`;
    // Turns that failed or were stopped aren't kept: the new question replaces them.
    this.#live.set(conversation, [{ key, question: prompt, answer: "", step: null, sources: null, status: "asking", problem: null, retry: options }]);
    this.#emit();

    const update = (change: Partial<Turn>) => {
      const turns = this.#live.get(conversation);
      if (turns?.[0]?.key !== key) return;
      this.#live.set(conversation, [{ ...turns[0], ...change }]);
      this.#emit();
    };
    const socket = this.options.question({
      onFrame: (frame) => { this.#frame(conversation, key, prompt, frame, update); },
      onLost: (reason) => {
        this.#running.delete(conversation);
        const again = reason === "dropped" || reason === "unavailable";
        update({ status: "failed", step: null, problem: LOST[reason], ...(again ? {} : { retry: null }) });
        if (reason === "no_workspace") this.options.onNoWorkspace?.();
      },
    });
    this.#running.set(conversation, {
      cancel: () => {
        socket.cancel();
        this.#running.delete(conversation);
        update({ status: "stopped", step: null });
      },
    });
    void socket.ask({
      prompt,
      deep: options.deep,
      ...(options.computers === undefined ? {} : { computers: options.computers }),
      ...(conversation === NEW ? {} : { conversationId: conversation }),
    });
  }

  /** Stop the answer in progress here. */
  stop(conversation: string): void {
    this.#running.get(conversation)?.cancel();
  }

  /** Stop everything: the page is going. */
  close(): void {
    for (const running of [...this.#running.values()]) running.cancel();
  }

  #frame(conversation: string, key: string, prompt: string, frame: AnswerFrame, update: (change: Partial<Turn>) => void): void {
    const turn = this.#live.get(conversation)?.[0];
    if (turn?.key !== key) return;
    switch (frame.type) {
      case "thinking_step":
        update({ step: frame.content, steps: [...(turn.steps ?? []), frame.content] });
        return;
      case "token":
        update({ status: "streaming", step: null, answer: turn.answer + frame.content });
        return;
      case "error":
        this.#running.delete(conversation);
        if (frame.code === "cancelled") {
          update({ status: "stopped", step: null });
          return;
        }
        update({ status: "failed", step: null, problem: frame.message, retry: RETRYABLE.has(frame.code) ? turn.retry : null });
        return;
      case "done": {
        this.#running.delete(conversation);
        const answer = frame.answer ?? turn.answer;
        this.#keep(frame.conversation_id, prompt, answer, frame.sources, frame.nodes_queried);
        this.#live.delete(conversation);
        this.#emit();
        if (conversation === NEW) this.options.onStarted?.(frame.conversation_id);
        return;
      }
    }
  }

  /** The finished turn, into the conversation's history as the server now holds it. */
  #keep(id: string, question: string, answer: string, sources: readonly Source[], computers: readonly string[]): void {
    const now = new Date().toISOString();
    this.options.queries.setQueryData<Message[]>(historyKeys.messages(id), (before = []) => {
      const seq = before.reduce((max, m) => Math.max(max, m.seq), 0);
      const n = String(++this.#n);
      this.#answered.set(`asked-${n}`, computers);
      return [
        ...before,
        { id: `asked-${n}`, conversation_id: id, seq: seq + 1, role: "user", content: question, metadata: { sources: [] }, created_at: now },
        { id: `answered-${n}`, conversation_id: id, seq: seq + 2, role: "assistant", content: answer, metadata: { sources: [...sources] }, created_at: now },
      ];
    });
    void this.options.queries.invalidateQueries({ queryKey: historyKeys.conversations });
  }

  #emit(): void {
    for (const listener of this.#listeners) listener();
  }
}

const EMPTY: readonly Turn[] = [];
