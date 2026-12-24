// The LLM client over fetch, its endpoints and the token counter (orchestrator/tests/test_llm.py, test_config.py).

import { describe, expect, it } from "vitest";
import { LLMStalled, LLMUnavailable } from "../src/errors.ts";
import { contentCeiling, endpoints, LLMClient, misconfigured, serverSentEvents, ServerTokens } from "../src/llm.ts";
import type { Rendered } from "../src/prompts.ts";
import { FakeLLM, signal } from "./fakes.ts";

const PROMPT: Rendered = { name: "answer", version: "v", messages: [{ role: "user", content: "hi" }] };
const VARS = { LLM_API_URL: "https://gpu.example/v1/", LLM_API_KEY: "key", LLM_TRUST_BOUNDARY: "internal", LLM_REWRITE_MODEL: "small", LLM_SQL_MODEL: "coder", LLM_DEEP_MODEL: "big", LLM_SYNTHESIS_MODEL: "big" };

type Seen = { url: string; init: RequestInit };

function client(responses: (Response | Error)[], vars: Record<string, string> = VARS, access: { clientId: string; clientSecret: string } | null = null) {
  const seen: Seen[] = [];
  const fetcher = (input: string | URL | Request, init?: RequestInit) => {
    seen.push({ url: input instanceof Request ? input.url : input.toString(), init: init ?? {} });
    const next = responses.shift();
    if (next === undefined) throw new Error("no more responses");
    return next instanceof Error ? Promise.reject(next) : Promise.resolve(next);
  };
  return { llm: new LLMClient(endpoints(vars), { fetch: fetcher, retries: 2, access }), seen };
}

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });

function sse(...events: string[]): Response {
  const encoder = new TextEncoder();
  const text = events.join("");
  // Split mid-line so the parser has to buffer.
  const parts = [text.slice(0, 7), text.slice(7, 40), text.slice(40)];
  return new Response(new ReadableStream({ start(c) { for (const p of parts) c.enqueue(encoder.encode(p)); c.close(); } }));
}

async function collect(it: AsyncIterable<string>): Promise<string[]> {
  const out: string[] = [];
  for await (const x of it) out.push(x);
  return out;
}

const EMBED = { ...VARS, LLM_EMBED_MODEL: "BAAI/bge-small-en-v1.5" };

describe("embed", () => {
  it("posts to /embeddings and returns the vectors in the order asked, whatever order they came", async () => {
    const { llm, seen } = client([json({ data: [{ index: 1, embedding: [0, 1] }, { index: 0, embedding: [1, 0] }] })], EMBED);
    expect(await llm.embed(["a", "b"], signal())).toEqual([[1, 0], [0, 1]]);
    expect(seen[0]?.url).toBe("https://gpu.example/v1/embeddings");
    expect(JSON.parse(seen[0]?.init.body as string)).toEqual({ model: "BAAI/bge-small-en-v1.5", input: ["a", "b"] });
  });

  it.each([
    ["too few", { data: [{ index: 0, embedding: [1] }] }],
    ["the same index twice", { data: [{ index: 0, embedding: [1] }, { index: 0, embedding: [1] }] }],
    ["not numbers", { data: [{ index: 0, embedding: ["x"] }, { index: 1, embedding: [1] }] }],
    ["no data", {}],
  ])("is unavailable on a malformed answer: %s", async (_name, body) => {
    await expect(client([json(body)], EMBED).llm.embed(["a", "b"], signal())).rejects.toThrow(LLMUnavailable);
  });

  it("is optional, and no content stage", () => {
    expect(misconfigured(endpoints(VARS))).toBeNull();
    const external = endpoints({ ...EMBED, LLM_EMBED_URL: "https://elsewhere.example/v1", LLM_EMBED_TRUST_BOUNDARY: "external" });
    expect(contentCeiling(external, "A")).toBeNull();
  });
});

describe("endpoints", () => {
  it("takes each stage's own URL and key where set, the default otherwise, and never another stage's model", () => {
    const e = endpoints({ ...VARS, LLM_SQL_URL: "https://sql.example/v1", LLM_SQL_API_KEY: "sql-key", LLM_SQL_TRUST_BOUNDARY: "external" });
    expect(e.synthesis).toEqual({ stage: "synthesis", url: "https://gpu.example/v1", apiKey: "key", model: "big", trustBoundary: "internal" });
    expect(e.sql).toEqual({ stage: "sql", url: "https://sql.example/v1", apiKey: "sql-key", model: "coder", trustBoundary: "external" });
    expect(e.rerank.model).toBe("");
  });

  it("is external unless said otherwise", () => {
    expect(endpoints({ LLM_API_URL: "https://x/v1" }).synthesis.trustBoundary).toBe("external");
  });

  it("needs every required stage, and https for an external one", () => {
    expect(misconfigured(endpoints(VARS))).toBeNull();
    expect(misconfigured(endpoints({ ...VARS, LLM_DEEP_MODEL: "" }))).toContain("LLM_DEEP_MODEL");
    expect(misconfigured(endpoints({ ...VARS, LLM_API_URL: "http://gpu.example/v1", LLM_TRUST_BOUNDARY: "external" }))).toContain("https://");
    expect(misconfigured(endpoints({ ...VARS, LLM_API_URL: "http://gpu.internal/v1" }))).toBeNull();
  });

  it("puts the ceiling on content when a content stage is external", () => {
    expect(contentCeiling(endpoints(VARS), "C")).toBeNull();
    expect(contentCeiling(endpoints({ ...VARS, LLM_RERANK_MODEL: "ce", LLM_RERANK_TRUST_BOUNDARY: "external" }), "C")).toBe("C");
    expect(contentCeiling(endpoints({ ...VARS, LLM_REWRITE_TRUST_BOUNDARY: "external" }), "C")).toBeNull(); // rewrite sees only the prompt
    expect(contentCeiling(endpoints({ ...VARS, LLM_TRUST_BOUNDARY: "external" }), "")).toBe("A");
  });
});

describe("the client", () => {
  it("completes, with the key and the Tunnel's service token", async () => {
    const { llm, seen } = client([json({ choices: [{ message: { content: "done" } }], usage: { prompt_tokens: 3 } })], VARS, { clientId: "id", clientSecret: "secret" });
    expect(await llm.complete("synthesis", PROMPT, { maxTokens: 5, signal: signal() })).toBe("done");
    const [call] = seen;
    expect(call?.url).toBe("https://gpu.example/v1/chat/completions");
    const headers = new Headers(call?.init.headers);
    expect(headers.get("Authorization")).toBe("Bearer key");
    expect(headers.get("CF-Access-Client-Id")).toBe("id");
    expect(JSON.parse(call?.init.body as string)).toEqual({ model: "big", messages: PROMPT.messages, max_tokens: 5 });
  });

  it("sends reasoning_effort only for a stage that sets it, and ignores a value it does not know", async () => {
    const ok = json({ choices: [{ message: { content: "SELECT 1" } }] });
    const set = client([ok], { ...VARS, LLM_SQL_REASONING_EFFORT: "none" });
    await set.llm.complete("sql", PROMPT, { signal: signal() });
    expect(JSON.parse(set.seen[0]?.init.body as string)).toEqual({ model: "coder", messages: PROMPT.messages, reasoning_effort: "none" });
    const other = client([json({ choices: [{ message: { content: "x" } }] })], { ...VARS, LLM_SQL_REASONING_EFFORT: "none", LLM_SYNTHESIS_REASONING_EFFORT: "max" });
    await other.llm.complete("synthesis", PROMPT, { signal: signal() });
    expect(JSON.parse(other.seen[0]?.init.body as string)).not.toHaveProperty("reasoning_effort");
  });

  it("answers nothing for no choices, and refuses a body that isn't a completion", async () => {
    expect(await client([json({ choices: [] })]).llm.complete("rewrite", PROMPT, { signal: signal() })).toBe("");
    await expect(client([json({ nope: 1 })]).llm.complete("rewrite", PROMPT, { signal: signal() })).rejects.toThrow(LLMUnavailable);
  });

  it("retries a server error or a dropped connection before the response, then gives up", async () => {
    const { llm, seen } = client([json({}, 503), new TypeError("network"), json({ choices: [{ message: { content: "ok" } }] })]);
    expect(await llm.complete("rewrite", PROMPT, { signal: signal() })).toBe("ok");
    expect(seen.length).toBe(3);
    await expect(client([json({}, 503), json({}, 503), json({}, 503)]).llm.complete("rewrite", PROMPT, { signal: signal() })).rejects.toThrow(LLMUnavailable);
  }, 10_000);

  it("never retries a refusal of the input", async () => {
    const { llm, seen } = client([json({ error: "the request quoted back" }, 400)]);
    const failure = await llm.complete("rewrite", PROMPT, { signal: signal() }).catch((e: unknown) => e);
    expect(failure).toBeInstanceOf(LLMUnavailable);
    expect((failure as Error).message).not.toContain("quoted");
    expect(seen.length).toBe(1);
  });

  it("is unavailable for a stage with no model", async () => {
    await expect(client([]).llm.rerank("q", ["a"], signal())).rejects.toThrow(LLMUnavailable);
    await expect(client([]).llm.embed(["q"], signal())).rejects.toThrow(LLMUnavailable);
  });

  it("streams tokens from server-sent events", async () => {
    const { llm, seen } = client([sse(
      'data: {"choices":[{"delta":{"role":"assistant"}}]}\n\n',
      'data: {"choices":[{"delta":{"content":"Hel"}}]}\r\n\r\n',
      ': a comment\ndata: {"choices":[{"delta":{"content":"lo"}}]}\n\n',
      'data: {"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":2}}\n\n',
      "data: [DONE]\n\n",
    )]);
    expect(await collect(llm.stream("synthesis", PROMPT, { signal: signal() }))).toEqual(["Hel", "lo"]);
    expect(JSON.parse(seen[0]?.init.body as string)).toMatchObject({ stream: true, stream_options: { include_usage: true } });
  });

  it("fails a stream that breaks, without retrying it", async () => {
    const { llm, seen } = client([sse('data: {"choices":[{"delta":{"content":"a"}}]}\n\n', "data: {not json\n\n"), json({})]);
    await expect(collect(llm.stream("synthesis", PROMPT, { signal: signal() }))).rejects.toThrow(LLMUnavailable);
    expect(seen.length).toBe(1);
  });

  it("scores with the cross-encoder, a missing index scoring lowest", async () => {
    const { llm, seen } = client([json({ results: [{ index: 1, relevance_score: 0.9 }, { index: 7, relevance_score: 1 }] })], { ...VARS, LLM_RERANK_MODEL: "ce" });
    expect(await llm.rerank("q", ["a", "b"], signal())).toEqual([Number.NEGATIVE_INFINITY, 0.9]);
    expect(seen[0]?.url).toBe("https://gpu.example/v1/rerank");
  });

  it("reads the context length once, and counts tokens at the server root", async () => {
    const { llm, seen } = client([json({ data: [{ id: "other", max_model_len: 1 }, { id: "big", max_model_len: 32768 }] }), json({ count: 12 })], { ...VARS, LLM_API_URL: "https://ctx.example/v1" });
    expect(await llm.contextLength("synthesis", signal())).toBe(32768);
    expect(await llm.contextLength("synthesis", signal())).toBe(32768);
    expect(await llm.countTokens("synthesis", "hello", signal())).toBe(12);
    expect(seen.map((s) => s.url)).toEqual(["https://ctx.example/v1/models", "https://ctx.example/tokenize"]);
    expect(JSON.parse(seen[1]?.init.body as string)).toEqual({ model: "big", prompt: "hello", add_special_tokens: false });
  });
});

describe("server-sent events", () => {
  it("joins a multi-line event and keeps a last one without a blank line", async () => {
    const body = new Response("data: a\ndata: b\n\ndata: c").body;
    if (body === null) throw new Error("no body");
    expect(await collect(serverSentEvents(body))).toEqual(["a\nb", "c"]);
  });
});

describe("token counting (P6.3)", () => {
  it("counts each distinct text once per question, the empty one never", async () => {
    let calls = 0;
    const counting = { countTokens: (_s: never, t: string) => { calls++; return Promise.resolve(t.length); } } as unknown as FakeLLM;
    const tokens = new ServerTokens(counting);
    expect(await tokens.count(["aaaa", "bb", "aaaa", ""], signal())).toEqual([4, 2, 4, 0]);
    expect(await tokens.count(["bb"], signal())).toEqual([2]);
    expect(calls).toBe(2);
  });

  it("asks at most eight at a time", async () => {
    let active = 0;
    let most = 0;
    const counting = {
      countTokens: async (_s: never, t: string) => {
        active++;
        most = Math.max(most, active);
        await new Promise((r) => setTimeout(r, 2));
        active--;
        return t.length;
      },
    } as unknown as FakeLLM;
    await new ServerTokens(counting).count(Array.from({ length: 40 }, (_, i) => `text ${String(i)}`), signal());
    expect(most).toBe(8);
  });
});

describe("server-sent events across reads", () => {
  it("reads a \\r\\n split between two reads as one line end", async () => {
    const encoder = new TextEncoder();
    const parts = ["data: a\r", "\ndata: b\r\n\r", "\n"];
    const body = new ReadableStream<Uint8Array>({ start(c) { for (const p of parts) c.enqueue(encoder.encode(p)); c.close(); } });
    expect(await collect(serverSentEvents(body))).toEqual(["a\nb"]);
  });
});

// --- timeouts ---------------------------------------------------------------------------------

const tok = (text: string) => `data: ${JSON.stringify({ choices: [{ delta: { content: text } }] })}\n\n`;
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** A server that answers with headers after `headersMs`, then one token every `everyMs` for `tokens` tokens, then stalls or ends. */
function slowServer(o: { headersMs?: number; everyMs: number; tokens: number; stall?: boolean }, seen: { signals: AbortSignal[] } = { signals: [] }) {
  return (_input: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const signal = init?.signal as AbortSignal;
    seen.signals.push(signal);
    const encoder = new TextEncoder();
    const body = new ReadableStream<Uint8Array>({
      async start(c) {
        signal.addEventListener("abort", () => { try { c.error(signal.reason); } catch { /* closed */ } }, { once: true });
        for (let i = 0; i < o.tokens; i++) {
          await sleep(o.everyMs);
          if (signal.aborted) return;
          c.enqueue(encoder.encode(tok(`t${String(i)} `)));
        }
        if (o.stall !== true) { c.enqueue(encoder.encode("data: [DONE]\n\n")); c.close(); }
      },
    });
    const respond = () => new Response(body);
    if (o.headersMs === undefined) return Promise.resolve(respond());
    return new Promise((resolve, reject) => {
      const t = setTimeout(() => { resolve(respond()); }, o.headersMs);
      signal.addEventListener("abort", () => { clearTimeout(t); reject(signal.reason as Error); }, { once: true });
    });
  };
}

describe("a stream's time", () => {
  it("has no whole-request cap: three times the old cap, tokens all along, succeeds", async () => {
    const llm = new LLMClient(endpoints(VARS), { fetch: slowServer({ everyMs: 30, tokens: 10 }), timeoutMs: 100, idleMs: 100, retries: 0 });
    const out = await collect(llm.stream("synthesis", PROMPT, { signal: signal() }));
    expect(out.length).toBe(10); // 300+ ms against a 100 ms cap
  });

  it("times out on idle when tokens stop, as LLMStalled (an LLMUnavailable)", async () => {
    const llm = new LLMClient(endpoints(VARS), { fetch: slowServer({ everyMs: 10, tokens: 3, stall: true }), timeoutMs: 1_000, idleMs: 80, retries: 0 });
    const got: string[] = [];
    const run = async () => { for await (const t of llm.stream("synthesis", PROMPT, { signal: signal() })) got.push(t); };
    await expect(run()).rejects.toThrow(LLMStalled);
    await expect(run()).rejects.toThrow(LLMUnavailable);
    expect(got.length).toBeGreaterThanOrEqual(3);
  });

  it("times out to the first byte: headers later than timeoutMs fail", async () => {
    const llm = new LLMClient(endpoints(VARS), { fetch: slowServer({ headersMs: 300, everyMs: 1, tokens: 1 }), timeoutMs: 60, idleMs: 1_000, retries: 0 });
    await expect(collect(llm.stream("synthesis", PROMPT, { signal: signal() }))).rejects.toThrow(LLMUnavailable);
  });

  it("is still ended by the caller's signal", async () => {
    const stop = new AbortController();
    const llm = new LLMClient(endpoints(VARS), { fetch: slowServer({ everyMs: 20, tokens: 100 }), timeoutMs: 1_000, idleMs: 1_000, retries: 0 });
    setTimeout(() => { stop.abort(new Error("deadline")); }, 60);
    await expect(collect(llm.stream("synthesis", PROMPT, { signal: stop.signal }))).rejects.toThrow("deadline");
  });
});

describe("a completion's time", () => {
  const completing = (ms: number) => (_i: string | URL | Request, init?: RequestInit) => new Promise<Response>((resolve, reject) => {
    const t = setTimeout(() => { resolve(json({ choices: [{ message: { content: "done" } }] })); }, ms);
    (init?.signal as AbortSignal).addEventListener("abort", () => { clearTimeout(t); reject((init?.signal as AbortSignal).reason as Error); }, { once: true });
  });

  it("honours a per-call timeout longer than the client's", async () => {
    const llm = new LLMClient(endpoints(VARS), { fetch: completing(150), timeoutMs: 50, retries: 0 });
    await expect(llm.complete("synthesis", PROMPT, { signal: signal() })).rejects.toThrow(LLMUnavailable);
    expect(await llm.complete("synthesis", PROMPT, { signal: signal(), timeoutMs: 1_000 })).toBe("done");
  });

  it("honours a per-call timeout shorter than the client's", async () => {
    const llm = new LLMClient(endpoints(VARS), { fetch: completing(300), timeoutMs: 5_000, retries: 0 });
    await expect(llm.complete("synthesis", PROMPT, { signal: signal(), timeoutMs: 40 })).rejects.toThrow(LLMUnavailable);
  });
});
