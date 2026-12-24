// Every call the pipeline makes to the LLM server, by stage (orchestrator/src/llm, REMEDIATION_PLAN.md P7.2).
//
// The server is OpenAI-compatible (vLLM and the like): chat completions, a cross-encoder
// `/v1/rerank`, `/v1/models` and, at the server root, `/tokenize`. Each stage has its own
// endpoint and model (endpoints()); the GPU pool sits behind a Cloudflare Tunnel, reached with
// its Access service token.
//
// - Every call has a timeout. A request is retried only before its response starts: a stream
//   that has started is never retried. A completion's timeout covers the whole call (a caller
//   may set it per call: a call queued behind others on a one-slot server waits longer). A
//   stream has no whole-call cap: a timeout to its first byte, then an idle timeout between
//   chunks, and the caller's signal (the question's deadline).
// - Every response is validated before it is used.
// - Any failure is LLMUnavailable: a code, never the server's error text, which can quote the request.
// - Each call is logged by stage, model, prompt name and version, token usage and time. Never its messages.

import { parseClearance } from "@swarm/contracts";
import { LLMStalled, LLMUnavailable } from "./errors.ts";
import { log } from "./log.ts";
import type { Message, Rendered } from "./prompts.ts";

export type LLMStage = "rewrite" | "sql" | "deep" | "synthesis" | "rerank" | "embed";
export const STAGES: readonly LLMStage[] = ["rewrite", "sql", "deep", "synthesis", "rerank", "embed"];
/** Stages a question cannot run without. Rerank and embed are optional. */
export const REQUIRED_STAGES: ReadonlySet<LLMStage> = new Set(["rewrite", "sql", "deep", "synthesis"]);
/** Stages that receive retrieved content or earlier turns: the ceiling applies when any of them is external. */
export const CONTENT_STAGES: ReadonlySet<LLMStage> = new Set(["sql", "deep", "synthesis", "rerank"]);

export interface Call {
  readonly maxTokens?: number;
  readonly signal: AbortSignal;
  /** A completion's whole-call timeout, replacing the client's default; a stream ignores it (its first-byte timeout is the client's). */
  readonly timeoutMs?: number;
}

/** What the pipeline needs of the LLM server (FakeLLM in the tests). */
export interface LLM {
  enabled(stage: LLMStage): boolean;
  complete(stage: LLMStage, prompt: Rendered, call: Call): Promise<string>;
  stream(stage: LLMStage, prompt: Rendered, call: Call): AsyncIterable<string>;
  /** A cross-encoder relevance score per document, in the documents' order. */
  rerank(query: string, documents: readonly string[], signal: AbortSignal): Promise<number[]>;
  /** One vector per text, in order. Routing's only: it must be the nodes' own embedding model (RFC 0001 §10.2). */
  embed(texts: readonly string[], signal: AbortSignal): Promise<number[][]>;
  /** The stage model's context length, or null if the server doesn't say. */
  contextLength(stage: LLMStage, signal: AbortSignal): Promise<number | null>;
  /** Tokens in `text` for the stage's model. */
  countTokens(stage: LLMStage, text: string, signal: AbortSignal): Promise<number>;
}

// --- Endpoints ----------------------------------------------------------------------------

export interface Endpoint {
  readonly stage: LLMStage;
  readonly url: string;
  readonly apiKey: string;
  readonly model: string;
  readonly trustBoundary: "internal" | "external";
  /**
   * The stage's reasoning budget, sent as the OpenAI-style `reasoning_effort` when set
   * (`LLM_<STAGE>_REASONING_EFFORT`). A reasoning model otherwise spends its completion cap on
   * thinking before the answer; "none" turns that off for a stage that needs only the answer.
   */
  readonly reasoningEffort?: ReasoningEffort;
}

export type ReasoningEffort = "none" | "low" | "medium" | "high";
const EFFORTS: readonly string[] = ["none", "low", "medium", "high"];

export function enabled(e: Endpoint): boolean {
  return e.url !== "" && e.model !== "";
}

/** The Worker's env: its vars and secrets configure the LLM server (wrangler.jsonc documents each). */
export type LLMVars = object;

function v(vars: LLMVars, name: string): string {
  const value = (vars as Record<string, unknown>)[name];
  return typeof value === "string" ? value.trim() : "";
}

function boundary(value: string): "internal" | "external" | null {
  return value === "internal" || value === "external" ? value : null;
}

/**
 * Each stage's endpoint: its own `LLM_<STAGE>_*` where set, the default `LLM_*` otherwise. Its
 * model is always its own: no stage falls back to another stage's model. An unset boundary is
 * `external`, the safe default.
 */
export function endpoints(vars: LLMVars): Record<LLMStage, Endpoint> {
  const out = {} as Record<LLMStage, Endpoint>;
  for (const stage of STAGES) {
    const p = `LLM_${stage.toUpperCase()}`;
    const effort = v(vars, `${p}_REASONING_EFFORT`).toLowerCase();
    out[stage] = {
      stage,
      url: (v(vars, `${p}_URL`) || v(vars, "LLM_API_URL")).replace(/\/+$/, ""),
      apiKey: v(vars, `${p}_API_KEY`) || v(vars, "LLM_API_KEY"),
      model: v(vars, `${p}_MODEL`),
      trustBoundary: boundary(v(vars, `${p}_TRUST_BOUNDARY`)) ?? boundary(v(vars, "LLM_TRUST_BOUNDARY")) ?? "external",
      ...(EFFORTS.includes(effort) ? { reasoningEffort: effort as ReasoningEffort } : {}),
    };
  }
  return out;
}

/** What is wrong with the configuration, or null: a required stage unset, an external one not https. */
export function misconfigured(all: Record<LLMStage, Endpoint>): string | null {
  for (const e of Object.values(all)) {
    if (!enabled(e)) {
      if (REQUIRED_STAGES.has(e.stage)) return `LLM_${e.stage.toUpperCase()}_MODEL and an endpoint URL are required`;
      continue;
    }
    if (!/^https?:\/\//.test(e.url)) return `LLM_${e.stage.toUpperCase()}_URL must be an http(s) URL`;
    if (e.trustBoundary === "external" && !e.url.startsWith("https://")) return `LLM_${e.stage.toUpperCase()}_URL must be https:// for an external endpoint`;
  }
  return null;
}

/**
 * The highest level any content sent to a model may have, or null for no limit: the
 * `EXTERNAL_MAX_LEVEL` var (default A) when any content stage's endpoint is external.
 * Rewrite sees only the prompt.
 */
export function contentCeiling(all: Record<LLMStage, Endpoint>, externalMaxLevel: string): string | null {
  const external = Object.values(all).some((e) => enabled(e) && e.trustBoundary === "external" && CONTENT_STAGES.has(e.stage));
  return external ? parseClearance(externalMaxLevel || "A") : null;
}

// --- The client ---------------------------------------------------------------------------

export interface ClientOptions {
  /** A completion's whole-call timeout, and a stream's timeout to its first byte. */
  readonly timeoutMs?: number;
  /** A stream is cut when no chunk arrives for this long (default 60 s). */
  readonly idleMs?: number;
  readonly retries?: number;
  /** The Tunnel's Access service token, sent on every call when set. */
  readonly access?: { readonly clientId: string; readonly clientSecret: string } | null;
  readonly fetch?: typeof fetch;
  /** Sent with every chat call when set (LLM_TEMPERATURE); the server's own default otherwise. */
  readonly temperature?: number | null;
}

/** Statuses worth one more try before the response starts, as the OpenAI client retries. */
const RETRYABLE = new Set([408, 409, 429]);

/** A status the call can't go on from, kept for the log. */
class BadStatus extends Error {
  readonly status: number;

  constructor(status: number) {
    super(`status ${String(status)}`);
    this.status = status;
  }
}
/** The server root: /tokenize lives there, not under /v1. */
const root = (url: string) => url.replace(/\/v1$/, "");

/** Context lengths read from /v1/models, once per isolate. */
const contextLengths = new Map<string, number | null>();

function record(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : null;
}

export class LLMClient implements LLM {
  readonly #endpoints: Record<LLMStage, Endpoint>;
  readonly #timeoutMs: number;
  readonly #idleMs: number;
  readonly #retries: number;
  readonly #access: ClientOptions["access"];
  readonly #fetch: typeof fetch;
  readonly #sampling: { temperature?: number };

  constructor(all: Record<LLMStage, Endpoint>, options: ClientOptions = {}) {
    this.#endpoints = all;
    this.#timeoutMs = options.timeoutMs ?? 60_000;
    this.#idleMs = options.idleMs ?? 60_000;
    this.#retries = options.retries ?? 2;
    this.#access = options.access ?? null;
    this.#fetch = options.fetch ?? ((input, init) => fetch(input, init));
    this.#sampling = typeof options.temperature === "number" ? { temperature: options.temperature } : {};
  }

  enabled(stage: LLMStage): boolean {
    return enabled(this.#endpoints[stage]);
  }

  #endpoint(stage: LLMStage): Endpoint {
    const e = this.#endpoints[stage];
    if (!enabled(e)) throw new LLMUnavailable();
    return e;
  }

  #failed(stage: LLMStage, err: unknown): LLMUnavailable {
    if (err instanceof LLMUnavailable) return err;
    log("llm_call_failed", {
      stage, error_type: err instanceof Error ? err.name : typeof err, ...(err instanceof BadStatus ? { status: err.status } : {}),
    });
    return new LLMUnavailable();
  }

  /** A POST or GET that has answered 2xx; retried on a network failure or a retryable status. */
  async #request(
    e: Endpoint, url: string, body: unknown, signal: AbortSignal, o: { timeoutMs?: number; hold?: { abort: () => void } } = {},
  ): Promise<Response> {
    const headers = new Headers({ "Content-Type": "application/json" });
    if (e.apiKey) headers.set("Authorization", `Bearer ${e.apiKey}`);
    if (this.#access) {
      headers.set("CF-Access-Client-Id", this.#access.clientId);
      headers.set("CF-Access-Client-Secret", this.#access.clientSecret);
    }
    for (let attempt = 0; ; attempt++) {
      const limit = o.timeoutMs ?? this.#timeoutMs;
      // A stream (`hold`) is timed to its headers only: the timer is cleared once they arrive, and the
      // caller then owns the body's time (idle) and can abort this attempt through `hold`.
      const own = new AbortController();
      const timer = o.hold === undefined ? null : setTimeout(() => { own.abort(new DOMException("timed out", "TimeoutError")); }, limit);
      const timeout = o.hold === undefined ? AbortSignal.timeout(limit) : own.signal;
      let response: Response | null = null;
      try {
        response = await this.#fetch(url, {
          method: body === undefined ? "GET" : "POST", headers, signal: AbortSignal.any([signal, timeout]),
          ...(body === undefined ? {} : { body: JSON.stringify(body) }),
        });
        if (o.hold !== undefined) o.hold.abort = () => { own.abort(new DOMException("stalled", "TimeoutError")); };
      } catch (err) {
        if (signal.aborted || attempt >= this.#retries) throw err;
      } finally {
        if (timer !== null) clearTimeout(timer);
      }
      if (response !== null) {
        if (response.ok) return response;
        await response.body?.cancel();
        if (!(RETRYABLE.has(response.status) || response.status >= 500) || attempt >= this.#retries) {
          throw new BadStatus(response.status);
        }
      }
      await new Promise((resolve) => setTimeout(resolve, 500 * 2 ** attempt));
    }
  }

  #logged(stage: LLMStage, e: Endpoint, prompt: Rendered | null, start: number, extra: Record<string, number> = {}): void {
    log("llm_generation", {
      purpose: stage, model: e.model.slice(0, 64), ms: Date.now() - start, ...extra,
      ...(prompt === null ? {} : { prompt_name: prompt.name, prompt_version: prompt.version }),
    });
  }

  async complete(stage: LLMStage, prompt: Rendered, call: Call): Promise<string> {
    const e = this.#endpoint(stage);
    const start = Date.now();
    try {
      const response = await this.#request(e, `${e.url}/chat/completions`, {
        model: e.model, messages: prompt.messages satisfies readonly Message[], ...this.#sampling, ...effortOf(e),
        ...(call.maxTokens === undefined ? {} : { max_tokens: call.maxTokens }),
      }, call.signal, call.timeoutMs === undefined ? {} : { timeoutMs: call.timeoutMs });
      const body = record(await response.json());
      if (body === null || !Array.isArray(body["choices"])) throw new TypeError("not a chat completion");
      const usage = record(body["usage"]);
      this.#logged(stage, e, prompt, start, usageOf(usage));
      const first = record(body["choices"][0]);
      if (first === null) return "";
      const content = record(first["message"])?.["content"];
      if (content !== undefined && content !== null && typeof content !== "string") throw new TypeError("not a chat completion");
      return content ?? "";
    } catch (err) {
      if (call.signal.aborted) throw err;
      throw this.#failed(stage, err);
    }
  }

  /** The stream's next event, or null at its end; LLMStalled when none comes within the idle time. */
  async #nextEvent(events: AsyncIterator<string>, hold: { abort: () => void }): Promise<string | null> {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const stalled = new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        log("llm_call_failed", { stage: "stream", error_type: "TimeoutError", idle_ms: this.#idleMs });
        hold.abort();
        reject(new LLMStalled());
      }, this.#idleMs);
    });
    try {
      const next = await Promise.race([events.next(), stalled]);
      return next.done === true ? null : next.value;
    } finally {
      clearTimeout(timer);
    }
  }

  async *stream(stage: LLMStage, prompt: Rendered, call: Call): AsyncIterable<string> {
    const e = this.#endpoint(stage);
    const start = Date.now();
    let usage: Record<string, number> = {};
    const hold = { abort: () => { /* set once the headers arrive */ } };
    try {
      const response = await this.#request(e, `${e.url}/chat/completions`, {
        model: e.model, messages: prompt.messages, stream: true, stream_options: { include_usage: true }, ...this.#sampling, ...effortOf(e),
        ...(call.maxTokens === undefined ? {} : { max_tokens: call.maxTokens }),
      }, call.signal, { hold });
      if (response.body === null) throw new TypeError("no stream");
      const events = serverSentEvents(response.body)[Symbol.asyncIterator]();
      try {
        for (;;) {
          const data = await this.#nextEvent(events, hold);
          if (data === null || data === "[DONE]") break;
          const chunk = record(JSON.parse(data));
          if (chunk === null) throw new TypeError("not a stream chunk");
          const u = record(chunk["usage"]);
          if (u !== null) usage = usageOf(u);
          const choices = chunk["choices"];
          const delta = Array.isArray(choices) ? record(record(choices[0])?.["delta"])?.["content"] : undefined;
          if (typeof delta === "string" && delta !== "") yield delta;
        }
      } finally {
        void events.return?.().catch(() => undefined);
      }
      this.#logged(stage, e, prompt, start, usage);
    } catch (err) {
      if (call.signal.aborted) throw err;
      throw this.#failed(stage, err);
    }
  }

  async embed(texts: readonly string[], signal: AbortSignal): Promise<number[][]> {
    const e = this.#endpoint("embed");
    const start = Date.now();
    try {
      const response = await this.#request(e, `${e.url}/embeddings`, { model: e.model, input: texts }, signal);
      const data = record(await response.json())?.["data"];
      if (!Array.isArray(data) || data.length !== texts.length) throw new TypeError("not an embeddings response");
      const vectors = new Array<number[]>(texts.length);
      for (const item of data) {
        const entry = record(item);
        const index = entry?.["index"];
        const embedding = entry?.["embedding"];
        if (typeof index !== "number" || !Number.isInteger(index) || index < 0 || index >= texts.length) throw new TypeError("not an embeddings response");
        if (!Array.isArray(embedding) || embedding.some((n) => typeof n !== "number")) throw new TypeError("not an embeddings response");
        vectors[index] = embedding as number[];
      }
      if (vectors.includes(undefined as unknown as number[])) throw new TypeError("not an embeddings response");
      this.#logged("embed", e, null, start, { count: texts.length });
      return vectors;
    } catch (err) {
      if (signal.aborted) throw err;
      throw this.#failed("embed", err);
    }
  }

  async rerank(query: string, documents: readonly string[], signal: AbortSignal): Promise<number[]> {
    const e = this.#endpoint("rerank");
    const start = Date.now();
    try {
      const response = await this.#request(e, `${e.url}/rerank`, { model: e.model, query, documents }, signal);
      const body = record(await response.json());
      const results = body?.["results"];
      if (!Array.isArray(results)) throw new TypeError("not a rerank response");
      const scores: number[] = documents.map(() => Number.NEGATIVE_INFINITY);
      for (const r of results) {
        const item = record(r);
        const index = item?.["index"];
        const score = item?.["relevance_score"];
        if (typeof index !== "number" || !Number.isInteger(index) || typeof score !== "number") throw new TypeError("not a rerank result");
        if (index >= 0 && index < documents.length) scores[index] = score;
      }
      this.#logged("rerank", e, null, start, { count: documents.length });
      return scores;
    } catch (err) {
      if (signal.aborted) throw err;
      throw this.#failed("rerank", err);
    }
  }

  async contextLength(stage: LLMStage, signal: AbortSignal): Promise<number | null> {
    const e = this.#endpoint(stage);
    const key = `${e.url}\0${e.model}`;
    if (contextLengths.has(key)) return contextLengths.get(key) ?? null;
    try {
      const response = await this.#request(e, `${e.url}/models`, undefined, signal);
      const data = record(await response.json())?.["data"];
      if (!Array.isArray(data)) throw new TypeError("not a model list");
      const model = data.map(record).find((m) => m?.["id"] === e.model);
      const length = model?.["max_model_len"];
      const found = typeof length === "number" && Number.isInteger(length) ? length : null;
      contextLengths.set(key, found);
      return found;
    } catch (err) {
      if (signal.aborted) throw err;
      throw this.#failed(stage, err);
    }
  }

  async countTokens(stage: LLMStage, text: string, signal: AbortSignal): Promise<number> {
    const e = this.#endpoint(stage);
    try {
      const response = await this.#request(e, `${root(e.url)}/tokenize`, { model: e.model, prompt: text, add_special_tokens: false }, signal);
      const count = record(await response.json())?.["count"];
      if (typeof count !== "number" || !Number.isInteger(count)) throw new TypeError("not a token count");
      return count;
    } catch (err) {
      if (signal.aborted) throw err;
      throw this.#failed(stage, err);
    }
  }
}

function effortOf(e: Endpoint): { reasoning_effort?: ReasoningEffort } {
  return e.reasoningEffort === undefined ? {} : { reasoning_effort: e.reasoningEffort };
}

function usageOf(usage: Record<string, unknown> | null): Record<string, number> {
  const out: Record<string, number> = {};
  for (const k of ["prompt_tokens", "completion_tokens"]) {
    const n = usage?.[k];
    if (typeof n === "number") out[k] = n;
  }
  return out;
}

/** The `data:` payloads of a server-sent event stream, one per event. */
export async function* serverSentEvents(body: ReadableStream<Uint8Array>): AsyncIterable<string> {
  const reader = body.pipeThrough(new TextDecoderStream()).getReader();
  let buffer = "";
  let data: string[] = [];
  const take = (line: string) => {
    if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /, ""));
  };
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      buffer += value;
      let newline: number;
      while ((newline = buffer.search(/\r\n|\r|\n/)) >= 0) {
        // A \r at the end may be half of a \r\n split across reads: wait for the rest.
        if (newline === buffer.length - 1 && buffer.endsWith("\r")) break;
        const line = buffer.slice(0, newline);
        buffer = buffer.slice(newline + (buffer.startsWith("\r\n", newline) ? 2 : 1));
        if (line === "") {
          if (data.length > 0) yield data.join("\n");
          data = [];
        } else {
          take(line);
        }
      }
    }
    take(buffer.replace(/\r$/, ""));
    if (data.length > 0) yield data.join("\n");
  } finally {
    reader.releaseLock();
  }
}

// --- Tokens (P6.3) ------------------------------------------------------------------------

/** Counting tokens the way the synthesis model does. */
export interface TokenCounter {
  count(texts: readonly string[], signal: AbortSignal): Promise<number[]>;
}

const TOKEN_CONCURRENCY = 8;

/**
 * The GPU server's `/tokenize` for the synthesis model, one counter per question: each
 * distinct text is counted once (the budget counts the question, the system prompt and every
 * document again for each plan), at most eight requests at a time.
 */
export class ServerTokens implements TokenCounter {
  readonly #llm: LLM;
  readonly #counted = new Map<string, Promise<number>>();
  #active = 0;
  readonly #waiting: (() => void)[] = [];

  constructor(llm: LLM) {
    this.#llm = llm;
  }

  async #slot<T>(work: () => Promise<T>): Promise<T> {
    if (this.#active >= TOKEN_CONCURRENCY) await new Promise<void>((resolve) => this.#waiting.push(resolve));
    this.#active++;
    try {
      return await work();
    } finally {
      this.#active--;
      this.#waiting.shift()?.();
    }
  }

  #one(text: string, signal: AbortSignal): Promise<number> {
    if (text === "") return Promise.resolve(0);
    let counted = this.#counted.get(text);
    if (counted === undefined) {
      counted = this.#slot(() => this.#llm.countTokens("synthesis", text, signal));
      counted.catch(() => { this.#counted.delete(text); });
      this.#counted.set(text, counted);
    }
    return counted;
  }

  count(texts: readonly string[], signal: AbortSignal): Promise<number[]> {
    return Promise.all(texts.map((t) => this.#one(t, signal)));
  }
}
