// Test doubles (orchestrator/tests/fakes.py and conftest.py): a scripted LLM, a deterministic
// token counter, and a transport whose retrievals the test answers.

import { parseClearance } from "@swarm/contracts";
import type { LLM, LLMStage, TokenCounter } from "../src/llm.ts";
import { length } from "../src/text.ts";
import type { Rendered } from "../src/prompts.ts";
import { type RetrieveAnswer, type RetrievedChunk, type RetrieveRequest, Session, type SessionNode, type Transport, type Turn } from "../src/session.ts";

export const NODES = { a: "00000000-0000-4000-8000-00000000000a", b: "00000000-0000-4000-8000-00000000000b", c: "00000000-0000-4000-8000-00000000000c" } as const;
export const ORG = "00000000-0000-4000-8000-0000000000f1";

export function signal(): AbortSignal {
  return new AbortController().signal;
}

type Reply = string | Error | ((prompt: Rendered) => string);

/**
 * Answers each stage from a script; records every prompt it was given. `replies[stage]` is a
 * list consumed in order (the last one repeats), a string, an error to throw, or a function.
 */
export class FakeLLM implements LLM {
  readonly #replies: Map<string, Reply[]>;
  readonly #rerank: boolean;
  readonly #context: number | null;
  readonly #rerankScore: (document: string) => number;
  readonly prompts: [string, Rendered][] = [];
  readonly reranked: [string, readonly string[]][] = [];

  constructor(replies: Partial<Record<LLMStage, Reply | Reply[]>> = {}, o: { rerank?: boolean; context?: number | null; rerankScore?: (document: string) => number } = {}) {
    this.#replies = new Map(Object.entries(replies).map(([k, v]) => [k, Array.isArray(v) ? [...v] : [v]]));
    this.#rerank = o.rerank ?? false;
    this.#context = o.context === undefined ? 4096 : o.context;
    this.#rerankScore = o.rerankScore ?? ((d) => d.length); // by default longest first: easy to assert
  }

  enabled(stage: LLMStage): boolean {
    return stage === "embed" ? false : stage !== "rerank" || this.#rerank;
  }

  #reply(stage: LLMStage, prompt: Rendered): string {
    this.prompts.push([stage, prompt]);
    const script = this.#replies.get(stage);
    if (script === undefined || script.length === 0) return ({ synthesis: "An answer.", deep: "DONE" } as Record<string, string>)[stage] ?? "";
    const reply = (script.length > 1 ? script.shift() : script[0]) as Reply;
    if (reply instanceof Error) throw reply;
    return typeof reply === "function" ? reply(prompt) : reply;
  }

  complete(stage: LLMStage, prompt: Rendered): Promise<string> {
    return Promise.resolve().then(() => this.#reply(stage, prompt));
  }

  async *stream(stage: LLMStage, prompt: Rendered): AsyncIterable<string> {
    const text = await this.complete(stage, prompt);
    for (let i = 0; i < text.length; i += 8) yield text.slice(i, i + 8);
  }

  embed(texts: readonly string[]): Promise<number[][]> {
    return Promise.resolve(texts.map(() => []));
  }

  rerank(query: string, documents: readonly string[]): Promise<number[]> {
    this.reranked.push([query, documents]);
    return Promise.resolve(documents.map((d) => this.#rerankScore(d)));
  }

  contextLength(): Promise<number | null> {
    return Promise.resolve(this.#context);
  }

  countTokens(_stage: LLMStage, text: string): Promise<number> {
    return Promise.resolve(Math.floor((length(text) + 3) / 4));
  }

  stagePrompts(stage: LLMStage): Rendered[] {
    return this.prompts.filter(([s]) => s === stage).map(([, p]) => p);
  }
}

/** One token per four code points. */
export class FakeTokens implements TokenCounter {
  count(texts: readonly string[]): Promise<number[]> {
    return Promise.resolve(texts.map((t) => Math.floor((length(t) + 3) / 4)));
  }
}

export function retrieved(text: string, score = 0.5, source = "doc.pdf", level = "A", metadata: Record<string, unknown> = {}): RetrievedChunk {
  const { vertical, ...rest } = metadata;
  return {
    text, score, source, chunk_id: `${source}#${text.slice(0, 8)}`, level: parseClearance(level),
    vertical: (vertical ?? "text") as RetrievedChunk["vertical"], metadata: rest,
  };
}

/** What a node answers: chunks, a whole answer, source names (`sources` mode), or a throw. */
function isList(a: unknown): a is readonly unknown[] {
  return Array.isArray(a);
}

/** A whole answer as a test writes it: `matchState` left out is null (an older node). */
export type GivenAnswer = Omit<RetrieveAnswer, "matchState"> & { readonly matchState?: RetrieveAnswer["matchState"] };

/** A node's answer from its verdict and results. */
export function stated(matchState: RetrieveAnswer["matchState"], results: readonly RetrievedChunk[] = []): RetrieveAnswer {
  return { ok: true, errorCode: null, results, sourceNames: [], matchState };
}

type Answer = (node: SessionNode, request: RetrieveRequest) => readonly RetrievedChunk[] | GivenAnswer | readonly string[];

export class FakeTransport implements Transport {
  readonly requests: [SessionNode, RetrieveRequest][] = [];
  readonly sent: ["thinking" | "token", string][] = [];
  readonly #answer: Answer;

  constructor(answer: Answer = () => []) {
    this.#answer = answer;
  }

  retrieve(node: SessionNode, request: RetrieveRequest): Promise<RetrieveAnswer> {
    this.requests.push([node, request]);
    return Promise.resolve().then(() => {
      const answer = this.#answer(node, request);
      if (!isList(answer)) return { ...answer, matchState: answer.matchState ?? null };
      if (request.mode === "sources") return { ok: true, errorCode: null, results: [], sourceNames: answer as string[], matchState: null };
      return { ok: true, errorCode: null, results: answer as RetrievedChunk[], sourceNames: [], matchState: null };
    });
  }

  emit(kind: "thinking" | "token", content: string): boolean {
    this.sent.push([kind, content]);
    return true;
  }

  events(kind: "thinking" | "token"): string[] {
    return this.sent.filter(([k]) => k === kind).map(([, c]) => c);
  }

  session(nodes: readonly SessionNode[], o: { prompt?: string; mode?: "normal" | "deep"; turns?: Turn[]; ceiling?: string | null; signal?: AbortSignal; deadlineMs?: number } = {}): Session {
    return new Session({
      sessionId: crypto.randomUUID(), orgId: ORG, prompt: o.prompt ?? "what changed?", mode: o.mode ?? "normal", turns: o.turns ?? [],
      nodes, deadlineMs: o.deadlineMs ?? 60_000, ceiling: o.ceiling ?? null, signal: o.signal ?? signal(),
    }, this);
  }
}

export const SESSION_NODES: SessionNode[] = [{ nodeId: NODES.a, name: "node-a" }, { nodeId: NODES.b, name: "node-b" }];
