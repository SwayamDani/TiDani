// Broad questions: coverage cues, the survey, proportional budgets, deep hops over documents.

import { HARD_CEILING_MS } from "@swarm/contracts";
import { afterEach, describe, expect, it, vi } from "vitest";
import { budgetsFor, evidenceFor, topKFor } from "../src/budgets.ts";
import { contextOptions } from "../src/engine.ts";
import { Cancelled, LLMStalled, LLMUnavailable, SessionFailure } from "../src/errors.ts";
import type { Call, LLMStage } from "../src/llm.ts";
import { MAP, SURVEY, type Rendered } from "../src/prompts.ts";
const isMap = (p: Rendered) => p.name === MAP || p.name === SURVEY;
import { BROAD_BUDGET_MS, CUT_NOTICE_DEADLINE, CUT_NOTICE_STALLED, MAP_CONCURRENCY, MAP_MAX_DOCUMENTS, QueryPipeline } from "../src/pipeline.ts";
import { coverageCue, parse, rewriteOf } from "../src/rewrite.ts";
import type { RetrieveRequest, SessionNode } from "../src/session.ts";
import { SURVEY_PROBES, SURVEY_READ_MAX_DOCUMENTS, SURVEY_READ_QUERY, SURVEY_TOP_K } from "../src/survey.ts";
import { FakeLLM, FakeTokens, FakeTransport, retrieved, SESSION_NODES } from "./fakes.ts";

/** An LLM that records the max_tokens of each streamed answer. */
class Recording extends FakeLLM {
  readonly ceilings: number[] = [];
  override async *stream(stage: LLMStage, prompt: Rendered, o?: { maxTokens?: number }): AsyncIterable<string> {
    this.ceilings.push(o?.maxTokens ?? -1);
    yield* super.stream(stage, prompt);
  }
}

const rewriteAs = (query_type: string) => JSON.stringify({ query: "q", verticals: ["text"], query_type, intent: "x", entities: {} });

describe("coverage cues", () => {
  it.each([
    "give me a detailed cheat sheet for my midterm covering each and every topic discussed in class",
    "Make a Cheatsheet", "cheat-sheet please", "chaet sheet for the exam", "build a study guide", "revision notes for finals",
    "summarize everything we covered", "what's covered in every lecture?", "list all the topics", "all topics in the course",
    "everything about the project", "everything in the folder", "EVERYTHING WE DISCUSSED", "tl;dr of my notes", "tldr",
    "walk me through the contract", "an overview of the handbook", "a summary of all my files", "summary of the whole thing",
    "combine facts from all my documents", "compare across all files", "what does each lecture cover", "explain each chapter",
    "key points of the whole course", "the entire contract", "each and every section", "each n every chapter",
  ])("%s is coverage", (question) => {
    expect(coverageCue(question)).not.toBeNull();
  });

  it.each([
    "what is the deadline for all new hires to submit I-9",
    "who is every member listed in the Q3 plan footnote",
    "what is the refund policy?",
    "does every employee get a laptop?",
    "when do we meet every week",
    "sum of all invoices over 500",
    "all of them agreed on the price",
    "what does section 4.2 say about termination",
    "what is the summary line of invoice 77",
  ])("%s is not", (question) => {
    expect(coverageCue(question)).toBeNull();
  });

  it("forces broad over the model's search or keyword, never over aggregate, and flags it", () => {
    const q = "make a cheat sheet for everything in class";
    expect(parse(rewriteAs("search"), q)).toMatchObject({ queryType: "broad", forcedBroad: true });
    expect(parse(rewriteAs("keyword"), q)).toMatchObject({ queryType: "broad", forcedBroad: true });
    expect(parse(rewriteAs("broad"), q)).toMatchObject({ queryType: "broad", forcedBroad: false });
    expect(parse(rewriteAs("aggregate"), q)).toMatchObject({ queryType: "aggregate", forcedBroad: false });
    expect(parse("not json", q)).toMatchObject({ queryType: "broad", forcedBroad: true });
    expect(rewriteOf("what is the refund policy?")).toMatchObject({ queryType: "search", forcedBroad: false });
    expect(parse(rewriteAs("search"), "who is every member listed in the Q3 plan footnote")).toMatchObject({ queryType: "search", forcedBroad: false });
  });

  it("judges a long prompt by its end, where the question is", () => {
    const pasted = `Send me a cheat sheet. ${"The customer wrote again about the invoice. ".repeat(40)}`;
    expect(coverageCue(`${pasted}What is the refund policy?`)).toBeNull();
    expect(coverageCue(`${pasted}Now write a study guide.`)).not.toBeNull();
  });
});

describe("budgets", () => {
  it.each([
    // context, ordinary answer, broad answer, ordinary evidence share of `available`, broad
    [8192, 2048, 4096], [32768, 2048, 4096], [131072, 7864, 15728],
  ])("answer ceilings at context %i", (ctx, ordinary, broad) => {
    expect(budgetsFor("search", ctx).answerTokens).toBe(ordinary);
    expect(budgetsFor("keyword", ctx).answerTokens).toBe(ordinary);
    expect(budgetsFor("broad", ctx).answerTokens).toBe(broad);
    expect(budgetsFor("aggregate", ctx).answerTokens).toBe(broad);
  });

  it("never gives the answer more than half a small context", () => {
    expect(budgetsFor("broad", 4096).answerTokens).toBe(2048);
  });

  it("evidence is a share of what is left; broad gets more; the override wins", () => {
    expect(evidenceFor(budgetsFor("search", 32768), 28000)).toBe(11200);
    expect(evidenceFor(budgetsFor("broad", 32768), 28000)).toBe(18200);
    expect(evidenceFor(budgetsFor("aggregate", 32768), 28000)).toBe(11200);
    expect(evidenceFor(budgetsFor("broad", 32768, { evidenceTokens: 3000 }), 28000)).toBe(3000);
  });

  it("an answer override wins, 0 and null mean proportional", () => {
    expect(budgetsFor("broad", 32768, { answerTokens: 1024 }).answerTokens).toBe(1024);
    expect(budgetsFor("broad", 32768, { answerTokens: 0 }).answerTokens).toBe(4096);
    expect(budgetsFor("broad", 32768, { answerTokens: null }).answerTokens).toBe(4096);
  });

  it("results per node: 15 ordinary, 40 broad and aggregate, within MAX_TOP_K", () => {
    expect([topKFor("search"), topKFor("keyword"), topKFor("broad"), topKFor("aggregate")]).toEqual([15, 15, 40, 40]);
    expect(contextOptions({}).evidenceTokens).toBeNull();
    expect(contextOptions({ CONTEXT_EVIDENCE_TOKENS: "3000" }).evidenceTokens).toBe(3000);
  });
});

// --- the survey -----------------------------------------------------------------------------

const TOPICS = ["ASLR", "stack canaries", "ROP", "shellcode", "heap overflow", "format strings", "fuzzing", "sandboxing", "TLS", "SQL injection", "XSS", "CSRF", "malware"];
const FILES = [...TOPICS.map((t, i) => `lecture${String(i + 1)}.pdf`), "exam-logistics.pdf"].slice(0, 13);
const QUESTION = "give me a detailed cheat sheet for my midterm covering each and every topic discussed in class";

/** 13 lecture files, each with several chunks; the question's own words match only the logistics chunks. */
function folder(files: readonly string[]) {
  const chunksOf = (file: string, topK: number) => Array.from({ length: Math.min(topK, 6) }, (_, i) =>
    file.startsWith("exam")
      ? retrieved(`Midterm logistics ${String(i)}: the exam covers class topics; bring a cheat sheet.`, 0.9, file)
      : retrieved(`Lecture on ${TOPICS[files.indexOf(file)] ?? "x"} part ${String(i)}: details of the mitigation.`, 0.2, file));
  return (node: SessionNode, r: RetrieveRequest) => {
    if (node.nodeId !== SESSION_NODES[0]?.nodeId) return r.mode === "sources" ? [] : [];
    if (r.mode === "sources") return [...files];
    if (r.mode !== "search") return [];
    const pinned = r.source_mentions[0];
    // Unpinned, the question's words reach only the logistics chunks.
    return pinned === undefined ? chunksOf("exam-logistics.pdf", r.top_k) : chunksOf(pinned, r.top_k);
  };
}

const pipeline = (llm: FakeLLM, o: { stages?: string; context?: number } = {}) =>
  new QueryPipeline(llm, new FakeTokens(), { contextTokens: o.context ?? 32768, answerTokens: 0, retrieveTimeoutMs: 5_000 },
    contextOptions({ CONTEXT_STAGES: o.stages ?? "cover,compress,budget" }));
const synthesisAnswer = (llm: FakeLLM) => llm.stagePrompts("synthesis").find((p) => !isMap(p))?.messages.at(-1)?.content ?? "";
const mapNames = (llm: FakeLLM) => llm.stagePrompts("synthesis").filter(isMap);

describe("the survey", () => {
  it("reads only the top documents once, and the answer sees material from every one of them", async () => {
    const llm = new FakeLLM({ rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "It covers a topic." : "Cheat sheet [1][2].") });
    const t = new FakeTransport(folder(FILES));
    const done = await pipeline(llm).run(t.session(SESSION_NODES, { prompt: QUESTION }));
    const pinned = t.requests.filter(([, r]) => r.mode === "search" && r.source_mentions.length === 1);
    // Only the top SURVEY_READ_MAX_DOCUMENTS are read, one search each (one node lists them); the 3 listed past them are not.
    for (const f of FILES.slice(0, SURVEY_READ_MAX_DOCUMENTS)) expect(pinned.filter(([, r]) => r.source_mentions[0] === f)).toHaveLength(1);
    expect(pinned).toHaveLength(SURVEY_READ_MAX_DOCUMENTS);
    expect(pinned.every(([, r]) => r.top_k === SURVEY_TOP_K && r.query === SURVEY_READ_QUERY)).toBe(true);
    expect(t.requests.some(([, r]) => r.mode === "sources" && r.top_k === 40)).toBe(true);
    expect(new Set(done.sources.map((s) => s.source)).size).toBeGreaterThanOrEqual(SURVEY_READ_MAX_DOCUMENTS);
    expect(mapNames(llm)).toHaveLength(MAP_MAX_DOCUMENTS); // only the top documents are mapped, not all 13
    expect(synthesisAnswer(llm)).toContain("It covers a topic.");
    done.sources.forEach((ref, i) => { expect(synthesisAnswer(llm)).toContain(`<document id="${String(i + 1)}" source="${ref.source}"`); });
    const steps = t.events("thinking");
    expect(steps[0]).toBe("Listing your documents...");
    expect(steps).toContain("Reading lecture1.pdf (1 of 10)...");
    expect(steps.at(-1)).toBe("Writing the answer...");
    expect(done.answer).toBe("Cheat sheet [1][2].");
  });

  it("asks for 40 results per node on the first search when a cue says broad", async () => {
    const t = new FakeTransport(folder(FILES));
    await pipeline(new FakeLLM({ rewrite: rewriteAs("search") })).run(t.session(SESSION_NODES, { prompt: QUESTION }));
    expect(t.requests.find(([, r]) => r.mode === "search")?.[1]).toMatchObject({ query: QUESTION, top_k: 40 });
  });

  it("without a cue and with the model saying search, nothing changes: no survey, 15 results, no map, no listing", async () => {
    const llm = new FakeLLM({ rewrite: rewriteAs("search") });
    const t = new FakeTransport(folder(FILES));
    const done = await pipeline(llm).run(t.session(SESSION_NODES, { prompt: "What does the midterm cover?" }));
    expect(t.requests.filter(([, r]) => r.mode === "sources")).toEqual([]);
    // The schema-card lookup (tabular only, SWA-7: spreadsheets are always searched) is not the question's search.
    expect(t.requests.filter(([, r]) => r.mode === "search" && r.verticals.join() !== "tabular").every(([, r]) => r.top_k === 15 && r.source_mentions.length === 0)).toBe(true);
    expect(mapNames(llm)).toHaveLength(0);
    expect(new Set(done.sources.map((s) => s.source))).toEqual(new Set(["exam-logistics.pdf"]));
    expect(t.events("thinking")).toEqual([]);
  });

  it("falls back to today's behaviour when the listing is empty or the node fails", async () => {
    const empty = new FakeTransport((node, r) => (r.mode === "sources" ? [] : folder(FILES)(node, r)));
    const llm = new FakeLLM({ rewrite: rewriteAs("broad") });
    const done = await pipeline(llm).run(empty.session(SESSION_NODES, { prompt: "describe everything in the course" }));
    expect(done.answer).toBe("An answer.");
    expect(empty.requests.filter(([, r]) => r.mode === "search" && r.source_mentions.length > 0)).toEqual([]);
    const failing = new FakeTransport((node, r) => {
      if (r.mode === "sources") throw new Error("node down");
      return folder(FILES)(node, r);
    });
    const done2 = await pipeline(new FakeLLM({ rewrite: rewriteAs("broad") })).run(failing.session(SESSION_NODES, { prompt: "describe everything in the course" }));
    expect(done2.answer).toBe("An answer.");
  });

  it("a failed read of one document does not fail the question", async () => {
    const t = new FakeTransport((node, r) => {
      if (r.mode === "search" && r.source_mentions[0] === "lecture3.pdf") throw new Error("boom");
      return folder(FILES)(node, r);
    });
    const done = await pipeline(new FakeLLM({ rewrite: rewriteAs("search") })).run(t.session(SESSION_NODES, { prompt: QUESTION }));
    expect(new Set(done.sources.map((s) => s.source)).size).toBeGreaterThanOrEqual(10);
    expect(done.sources.map((s) => s.source)).not.toContain("lecture3.pdf");
  });

  it("keeps a document the survey got no notes for, as its own text, so the folder is still covered", async () => {
    const llm = new FakeLLM({ rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "" : "ok") });
    const done = await pipeline(llm).run(new FakeTransport(folder(FILES)).session(SESSION_NODES, { prompt: QUESTION }));
    expect(new Set(done.sources.map((s) => s.source)).size).toBeGreaterThanOrEqual(10);
  });

  it("does not throw the cut's way: a lecture scoring far below the best stays (reranker on, cut on)", async () => {
    const llm = new FakeLLM({ rewrite: rewriteAs("search") }, { rerank: true });
    const done = await pipeline(llm, { stages: "cut,cover,compress,budget,mmr" }).run(new FakeTransport(folder(FILES)).session(SESSION_NODES, { prompt: QUESTION }));
    expect(new Set(done.sources.map((s) => s.source)).size).toBeGreaterThanOrEqual(10);
  });

  it("uses the answer ceiling of a broad question, and CONTEXT_STAGES need not name mapreduce or mmr", async () => {
    const llm = new Recording({ rewrite: rewriteAs("search") });
    await pipeline(llm, { stages: "" }).run(new FakeTransport(folder(FILES)).session(SESSION_NODES, { prompt: QUESTION }));
    expect(llm.ceilings).toEqual([4096]);
    expect(mapNames(llm).length).toBeGreaterThan(0);
  });

  it("an ordinary question is answered with 2048", async () => {
    const llm = new Recording({ rewrite: rewriteAs("search") });
    await pipeline(llm).run(new FakeTransport(folder(FILES)).session(SESSION_NODES, { prompt: "what is the late policy?" }));
    expect(llm.ceilings).toEqual([2048]);
  });
});

describe("deep mode for a broad question", () => {
  const MANY = Array.from({ length: 30 }, (_, i) => `doc${String(i + 1).padStart(2, "0")}.pdf`);
  const many = (node: SessionNode, r: RetrieveRequest) => {
    if (node.nodeId !== SESSION_NODES[0]?.nodeId) return [];
    if (r.mode === "sources") return [...MANY];
    if (r.mode !== "search") return [];
    return [retrieved(`Text of ${r.source_mentions[0] ?? "general"}`, 0.3, r.source_mentions[0] ?? "doc01.pdf")];
  };

  it("walks the documents the survey did not read, three a hop, then stops, without asking the model", async () => {
    const llm = new FakeLLM({ rewrite: rewriteAs("broad") });
    const t = new FakeTransport(many);
    const done = await pipeline(llm).run(t.session(SESSION_NODES, { prompt: "summarize everything", mode: "deep" }));
    const searched = t.requests.filter(([, r]) => r.mode === "search" && r.source_mentions.length === 1).map(([, r]) => r.source_mentions[0]);
    expect(new Set(searched).size).toBe(30); // 10 by the survey, the other 20 by seven hops of three (deep mode reads on)
    expect(searched.length).toBe(30); // none twice
    expect(llm.stagePrompts("deep")).toHaveLength(0);
    expect(t.requests.filter(([, r]) => r.mode === "sources")).toHaveLength(SESSION_NODES.length * (1 + SURVEY_PROBES.length)); // listed once (the question and each probe), shared with the hops
    expect(t.events("thinking").filter((s) => s.startsWith("Reading doc11") || s.startsWith("Reading doc14"))).toHaveLength(2);
    expect(done.contextNote ?? "").toContain("doc30");
  });

  it("leaves a non-broad deep question to the model", async () => {
    const llm = new FakeLLM({ rewrite: rewriteAs("search"), deep: ["follow up", "DONE"] });
    const t = new FakeTransport(many);
    await pipeline(llm).run(t.session(SESSION_NODES.slice(0, 1), { prompt: "what is the late policy?", mode: "deep" }));
    expect(llm.stagePrompts("deep")).toHaveLength(2);
  });
});

describe("the survey's notes", () => {
  it("asks each document what it teaches, not what helps answer the question, and says so in the prompt", async () => {
    const llm = new FakeLLM({ rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "- a topic" : "ok") });
    await pipeline(llm).run(new FakeTransport(folder(FILES)).session(SESSION_NODES, { prompt: QUESTION }));
    const names = mapNames(llm).map((p) => p.name);
    expect(names.length).toBeGreaterThanOrEqual(10);
    expect(new Set(names)).toEqual(new Set([SURVEY]));
    for (const p of mapNames(llm)) expect(p.messages.at(-1)?.content).not.toContain(QUESTION);
  });

  it("a model that answers NONE to a survey note is not taken for 'nothing here': the document stays", async () => {
    const llm = new FakeLLM({ rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "NONE" : "ok") });
    const done = await pipeline(llm).run(new FakeTransport(folder(FILES)).session(SESSION_NODES, { prompt: QUESTION }));
    expect(new Set(done.sources.map((s) => s.source)).size).toBeGreaterThanOrEqual(10);
    // The answer reads the lectures' own text, never the word NONE as a lecture's notes.
    expect(synthesisAnswer(llm)).not.toMatch(/>\s*NONE\s*</);
  });
});


// --- time -------------------------------------------------------------------------------------

/** A one-slot server: survey notes are made one at a time, each taking `ms`, however many are asked at once. */
class OneSlot extends FakeLLM {
  #tail: Promise<void> = Promise.resolve();
  readonly noted: string[] = [];
  /** When the answer's stream began (the end of the broad path's own work). */
  answeredAt = 0;

  constructor(replies: ConstructorParameters<typeof FakeLLM>[0], readonly ms: number, o: ConstructorParameters<typeof FakeLLM>[1] = {}) {
    super(replies, o);
  }

  override stream(stage: LLMStage, prompt: Rendered): AsyncIterable<string> {
    this.answeredAt = Date.now();
    return super.stream(stage, prompt);
  }

  override complete(stage: LLMStage, prompt: Rendered, call?: Call): Promise<string> {
    if (!isMap(prompt)) return super.complete(stage, prompt);
    const mine = this.#tail.then(async () => {
      if (call?.signal.aborted) throw new Cancelled();
      await new Promise<void>((resolve, reject) => {
        const t = setTimeout(resolve, this.ms);
        call?.signal.addEventListener("abort", () => { clearTimeout(t); reject(new Cancelled()); }, { once: true });
      });
      this.noted.push(prompt.messages.at(-1)?.content ?? "");
      return super.complete(stage, prompt);
    });
    this.#tail = mine.then(() => undefined, () => undefined);
    return mine;
  }
}

/** A server that takes `ms` for each note call and runs any number at once; counts the most it ran together. */
class Parallel extends FakeLLM {
  peak = 0;
  done = 0;
  answeredAt = 0;
  #running = 0;

  constructor(replies: ConstructorParameters<typeof FakeLLM>[0], readonly ms: number) {
    super(replies);
  }

  override stream(stage: LLMStage, prompt: Rendered): AsyncIterable<string> {
    this.answeredAt = Date.now();
    return super.stream(stage, prompt);
  }

  override async complete(stage: LLMStage, prompt: Rendered): Promise<string> {
    if (!isMap(prompt)) return super.complete(stage, prompt);
    this.peak = Math.max(this.peak, ++this.#running);
    try {
      await new Promise<void>((resolve) => setTimeout(resolve, this.ms));
    } finally { this.#running--; }
    this.done++;
    return super.complete(stage, prompt);
  }
}

/** An answer stream that gives `head`, then ends the way `then` says. */
class Streaming extends FakeLLM {
  constructor(readonly head: string[], readonly then: "hang" | "stall" | "unavailable", replies: ConstructorParameters<typeof FakeLLM>[0] = {}, o: ConstructorParameters<typeof FakeLLM>[1] = {}) {
    super(replies, o);
  }

  override async *stream(_stage: LLMStage, _prompt: Rendered, call?: Call): AsyncIterable<string> {
    yield* this.head;
    if (this.then === "stall") throw new LLMStalled();
    if (this.then === "unavailable") throw new LLMUnavailable();
    await new Promise<never>((_, reject) => { call?.signal.addEventListener("abort", () => { reject(new Cancelled()); }, { once: true }); });
  }
}

/** An answer that keeps producing a token every `everyMs`, `count` times, however long that takes. */
class Trickle extends FakeLLM {
  constructor(readonly everyMs: number, readonly count: number, replies: ConstructorParameters<typeof FakeLLM>[0] = {}) {
    super(replies);
  }

  override async *stream(_stage: LLMStage, _prompt: Rendered, call?: Call): AsyncIterable<string> {
    for (let i = 0; i < this.count; i++) {
      await new Promise<void>((resolve, reject) => {
        const t = setTimeout(resolve, this.everyMs);
        call?.signal.addEventListener("abort", () => { clearTimeout(t); reject(new Cancelled()); }, { once: true });
      });
      yield `t${String(i)} `;
    }
  }
}

/** Run the pipeline under fake time until it settles. */
async function settle<T>(work: Promise<T>, ms = 400_000): Promise<PromiseSettledResult<T>> {
  const outcome = work.then((value) => ({ status: "fulfilled", value }) as const, (reason: unknown) => ({ status: "rejected", reason }) as const);
  await vi.advanceTimersByTimeAsync(ms);
  return outcome;
}

describe("a broad question that is short of time", () => {
  afterEach(() => { vi.useRealTimers(); });
  const session = (t: FakeTransport) => t.session(SESSION_NODES, { prompt: QUESTION, deadlineMs: 120_000 });

  it("cuts a map that would run past the broad budget, keeps the notes it made, and gives every other document an excerpt", async () => {
    vi.useFakeTimers();
    const llm = new OneSlot({ rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "- a note" : "ok") }, 6_000);
    const t = new FakeTransport(folder(FILES));
    const began = Date.now();
    const out = await settle(pipeline(llm).run(session(t)));
    if (out.status !== "fulfilled") throw new Error("the question failed");
    expect(out.value.answer).toBe("ok");
    expect(llm.noted).toHaveLength(3); // 3 x 6 s fit in the 20 s; the fourth is cut at the deadline
    expect(llm.answeredAt - began).toBeLessThanOrEqual(BROAD_BUDGET_MS + 1_000);
    const seen = synthesisAnswer(llm);
    // Notes where there were notes, and text for the rest: every mapped document is still in what the answer reads.
    expect(seen.match(/- a note/g)?.length).toBe(llm.noted.length);
    for (const file of FILES.slice(0, MAP_MAX_DOCUMENTS - 1)) expect(seen).toContain(`source="${file}"`);
    expect(seen.match(/<document /g)).toHaveLength(MAP_MAX_DOCUMENTS); // not the 13 listed, not the wide set of chunks
  });

  it("holds the answer to the budget when no note call can finish in it", async () => {
    vi.useFakeTimers();
    const llm = new OneSlot({ rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "- a note" : "ok") }, 30_000);
    const began = Date.now();
    const out = await settle(pipeline(llm).run(session(new FakeTransport(folder(FILES)))));
    expect(out.status).toBe("fulfilled");
    expect(llm.noted).toHaveLength(0);
    expect(llm.answeredAt - began).toBeLessThanOrEqual(BROAD_BUDGET_MS + 1_000);
    expect(synthesisAnswer(llm).match(/<document /g)).toHaveLength(MAP_MAX_DOCUMENTS); // excerpts, one per document
  });

  it("maps the top documents concurrently, MAP_CONCURRENCY at a time, well inside the budget", async () => {
    vi.useFakeTimers();
    const llm = new Parallel({ rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "- a note" : "ok") }, 5_000);
    const began = Date.now();
    const out = await settle(pipeline(llm).run(session(new FakeTransport(folder(FILES)))));
    expect(out.status).toBe("fulfilled");
    expect(llm.peak).toBe(MAP_CONCURRENCY);
    expect(llm.done).toBe(MAP_MAX_DOCUMENTS); // two waves of 5 s
    expect(llm.answeredAt - began).toBeLessThanOrEqual(BROAD_BUDGET_MS);
  });

  it("skips the cross-encoder for a surveyed broad question", async () => {
    const llm = new FakeLLM({ rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "- a note" : "ok") }, { rerank: true });
    await pipeline(llm).run(new FakeTransport(folder(FILES)).session(SESSION_NODES, { prompt: QUESTION }));
    expect(llm.reranked).toEqual([]);
    expect(new Set(mapNames(llm).map((p) => p.messages.at(-1)?.content.match(/source="([^"]+)"/)?.[1])).size).toBeGreaterThanOrEqual(MAP_MAX_DOCUMENTS);
  });

  it("finishes done with a notice when the answer goes quiet for IDLE_GRACE_MS after it started", async () => {
    vi.useFakeTimers();
    const llm = new Streaming(["Cheat ", "sheet: "], "hang", { rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "- a note" : "ok") });
    const t = new FakeTransport(folder(FILES));
    const out = await settle(pipeline(llm).run(session(t)));
    if (out.status !== "fulfilled") throw new Error("the question failed");
    expect(out.value.answer).toBe(`Cheat sheet: ${CUT_NOTICE_DEADLINE}`);
    expect(t.events("token").join("")).toBe(`Cheat sheet: ${CUT_NOTICE_DEADLINE}`);
    expect(out.value.sources.length).toBeGreaterThan(5); // the sources it had are kept
    expect(out.value.telemetry.outcome).toBe("ok");
  });

  it("lets an answer that keeps producing tokens run past the question's deadline", async () => {
    vi.useFakeTimers();
    // 12 tokens, 30 s apart: 360 s, three times the 120 s deadline, and 90 s of silence never happens.
    const llm = new Trickle(30_000, 12, { rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "- a note" : "ok") });
    const out = await settle(pipeline(llm).run(session(new FakeTransport(folder(FILES)))), 600_000);
    if (out.status !== "fulfilled") throw new Error("the question failed");
    expect(out.value.answer).toBe(Array.from({ length: 12 }, (_, i) => `t${String(i)} `).join(""));
  });

  it("ends a never-quiet answer at the hard ceiling, with the notice, still done", async () => {
    vi.useFakeTimers();
    const llm = new Trickle(30_000, 100_000, { rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "- a note" : "ok") });
    const out = await settle(pipeline(llm).run(session(new FakeTransport(folder(FILES)))), HARD_CEILING_MS + 120_000);
    if (out.status !== "fulfilled") throw new Error("the question failed");
    expect(out.value.answer.endsWith(CUT_NOTICE_DEADLINE)).toBe(true);
    expect(out.value.answer.length).toBeLessThan(HARD_CEILING_MS / 30_000 * 4 + 200);
  });

  it("says so when the model went quiet", async () => {
    const llm = new Streaming(["Partial"], "stall", { rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "- a note" : "ok") });
    const done = await pipeline(llm).run(new FakeTransport(folder(FILES)).session(SESSION_NODES, { prompt: QUESTION }));
    expect(done.answer).toBe(`Partial${CUT_NOTICE_STALLED}`);
  });

  it("still fails when the deadline comes before the first token, with deadline_exceeded", async () => {
    vi.useFakeTimers();
    const llm = new Streaming([], "hang", { rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "- a note" : "ok") });
    const out = await settle(pipeline(llm).run(session(new FakeTransport(folder(FILES)))));
    expect(out.status).toBe("rejected");
    expect(out.status === "rejected" && out.reason).toMatchObject({ code: "deadline_exceeded" });
    expect(out.status === "rejected" && out.reason).toBeInstanceOf(SessionFailure);
  });

  it("still fails with llm_unavailable when the server breaks mid-answer (not a time-out)", async () => {
    const llm = new Streaming(["Partial"], "unavailable", { rewrite: rewriteAs("search"), synthesis: (p) => (isMap(p) ? "- a note" : "ok") });
    await expect(pipeline(llm).run(new FakeTransport(folder(FILES)).session(SESSION_NODES, { prompt: QUESTION }))).rejects.toMatchObject({ code: "llm_unavailable" });
  });
});
