// What a node says about its own answer (match_state, metadata.match) and how the pipeline
// acts on it: no_match, weak results judged by the reranker, relative sources, and the logs.

import { afterEach, beforeEach, describe, expect, it, type MockInstance, vi } from "vitest";
import { contextOptions, DEFAULT_WEAK_MIN_SCORE, NOT_IN_SOURCES } from "../src/engine.ts";
import { QueryPipeline } from "../src/pipeline.ts";
import { search } from "../src/retrieve.ts";
import type { RetrievedChunk, SessionNode } from "../src/session.ts";
import { FakeLLM, FakeTokens, FakeTransport, NODES, retrieved, stated } from "./fakes.ts";

const QUESTION = "What changed in revenue last quarter?";
const THREE: SessionNode[] = [
  { nodeId: NODES.a, name: "node-a" }, { nodeId: NODES.b, name: "node-b" }, { nodeId: NODES.c, name: "node-c" },
];
const WEAK_1 = "Weak lead: a revenue memo from 2019.";
const WEAK_2 = "Weak lead: the revenue policy handbook.";
const STRONG = "Revenue grew 12% last quarter.";

let logs: MockInstance<(...args: unknown[]) => void>;
beforeEach(() => {
  logs = vi.spyOn(console, "log").mockImplementation(() => undefined);
});
afterEach(() => {
  vi.restoreAllMocks();
});

const events = (): Record<string, unknown>[] => logs.mock.calls.map((c) => JSON.parse(String(c[0])) as Record<string, unknown>);
const eventsOf = (name: string) => events().filter((e) => e["event"] === name);

function rewriteReply(): string {
  return JSON.stringify({ query: "revenue change last quarter", verticals: ["text"], query_type: "search", intent: "finance", entities: {} });
}

/** The reranker's score for a document: low for the weak leads, high for anything else. */
const scoreOf = (low: number, high = 0.9) => (d: string) => (d.startsWith("Weak lead") ? low : high);

function pipelineFor(llm: FakeLLM, vars: Record<string, string> = {}): QueryPipeline {
  return new QueryPipeline(llm, new FakeTokens(), { contextTokens: 0, answerTokens: 256, retrieveTimeoutMs: 5_000 }, contextOptions(vars));
}

const weak = (text: string, source: string, metadata: Record<string, unknown> = {}) => retrieved(text, 0.3, source, "A", metadata);

interface Run {
  readonly done: Awaited<ReturnType<QueryPipeline["run"]>>;
  readonly llm: FakeLLM;
  readonly t: FakeTransport;
  /** Every synthesis prompt, joined. */
  readonly seen: string;
}

async function ask(
  answers: Record<string, ReturnType<typeof stated>>, o: { rerank?: boolean; low?: number; vars?: Record<string, string>; nodes?: SessionNode[] } = {},
): Promise<Run> {
  const llm = new FakeLLM({ rewrite: rewriteReply(), synthesis: "Revenue grew [1]." }, { rerank: o.rerank ?? false, rerankScore: scoreOf(o.low ?? 0.2) });
  const t = new FakeTransport((node, request) => (request.mode === "search" ? (answers[node.nodeId] ?? stated(null)) : []));
  const done = await pipelineFor(llm, o.vars).run(t.session(o.nodes ?? THREE, { prompt: QUESTION }));
  const seen = llm.stagePrompts("synthesis").map((p) => p.messages.map((m) => m.content).join("\n")).join("\n");
  return { done, llm, t, seen };
}

describe("a node that says no_match", () => {
  it("contributes nothing, is no failure, and the answer comes from the other nodes", async () => {
    const { done, seen } = await ask({
      [NODES.a]: stated("no_match"), [NODES.b]: stated("match", [retrieved(STRONG, 0.9, "q3.pdf")]), [NODES.c]: stated("no_match"),
    });
    expect(seen).toContain(STRONG);
    expect(done.sources.map((s) => s.source)).toEqual(["q3.pdf"]);
    expect(eventsOf("retrieve_node_failed")).toEqual([]);
    expect(eventsOf("retrieve_node_refused")).toEqual([]);
    expect(eventsOf("retrieve_fan_out_done")[0]).toMatchObject({ answered: 3, no_match: 2, weak: 0 });
    expect(eventsOf("pipeline_nothing_answers")).toEqual([]);
  });

  it("from every node ends in NOT_IN_SOURCES without asking the synthesis model", async () => {
    const { done, llm, t } = await ask({ [NODES.a]: stated("no_match"), [NODES.b]: stated("no_match"), [NODES.c]: stated("no_match") });
    expect(done.answer).toBe(NOT_IN_SOURCES);
    expect(t.events("token").join("")).toBe(NOT_IN_SOURCES);
    expect(done.sources).toEqual([]);
    expect(llm.stagePrompts("synthesis")).toHaveLength(0);
    expect(eventsOf("pipeline_nothing_answers")).toMatchObject([{ reason: "no_match" }]);
    expect(eventsOf("retrieve_node_refused")).toEqual([]);
  });
});

describe("weak results", () => {
  const mixed = {
    [NODES.a]: stated("no_match"), [NODES.b]: stated("weak", [weak(WEAK_1, "memo.pdf")]), [NODES.c]: stated("match", [retrieved(STRONG, 0.9, "q3.pdf")]),
  };

  it("are kept in a mixed answer only when the reranker scores them at the minimum or above", async () => {
    const kept = await ask(mixed, { rerank: true, low: 0.7 });
    expect(kept.seen).toContain(STRONG);
    expect(kept.seen).toContain(WEAK_1);
    const dropped = await ask(mixed, { rerank: true, low: 0.2 });
    expect(dropped.seen).toContain(STRONG); // a "match" chunk is never touched
    expect(dropped.seen).not.toContain(WEAK_1);
    const edge = await ask(mixed, { rerank: true, low: DEFAULT_WEAK_MIN_SCORE });
    expect(edge.seen).toContain(WEAK_1); // at least, not above
    expect(eventsOf("context_weak").at(-1)).toMatchObject({ weak: 1, weakKept: 1, other: 1, reranked: true });
  });

  it("all rejected by the reranker: exactly NOT_IN_SOURCES, no synthesis prompt, no sources", async () => {
    const { done, llm, t } = await ask({
      [NODES.a]: stated("weak", [weak(WEAK_1, "memo.pdf")]), [NODES.b]: stated("weak", [weak(WEAK_2, "handbook.pdf")]), [NODES.c]: stated("no_match"),
    }, { rerank: true, low: 0.2 });
    expect(done.answer).toBe(NOT_IN_SOURCES);
    expect(t.events("token").join("")).toBe(NOT_IN_SOURCES);
    expect(llm.stagePrompts("synthesis")).toHaveLength(0);
    expect(done.sources).toEqual([]);
    expect(done.telemetry.outcome).toBe("no_results");
    expect(eventsOf("pipeline_nothing_answers")).toMatchObject([{ reason: "weak_rejected" }]);
  });

  it("all accepted by the reranker: the synthesis sees and cites them", async () => {
    const { done, seen } = await ask({
      [NODES.a]: stated("weak", [weak(WEAK_1, "memo.pdf")]), [NODES.b]: stated("weak", [weak(WEAK_2, "handbook.pdf")]), [NODES.c]: stated("no_match"),
    }, { rerank: true, low: 0.8 });
    expect(seen).toContain(WEAK_1);
    expect(seen).toContain(WEAK_2);
    expect(done.answer).toBe("Revenue grew [1].");
    expect(done.sources.map((s) => s.source).sort()).toEqual(["handbook.pdf", "memo.pdf"]);
  });

  it("a lone weak result is still scored by the reranker, and kept when it clears the minimum", async () => {
    const lone = { [NODES.a]: stated("weak", [weak(WEAK_1, "memo.md")]), [NODES.b]: stated("no_match"), [NODES.c]: stated("no_match") };
    const kept = await ask(lone, { rerank: true, low: 0.8 });
    expect(kept.llm.reranked.length).toBeGreaterThan(0);
    expect(kept.seen).toContain(WEAK_1);
    const dropped = await ask(lone, { rerank: true, low: 0.1 });
    expect(dropped.done.answer).toBe(NOT_IN_SOURCES);
  });

  it("with the reranker off are dropped by default, and the answer is the refusal", async () => {
    const weakOnly = { [NODES.a]: stated("weak", [weak(WEAK_1, "memo.pdf")]), [NODES.b]: stated("weak", [weak(WEAK_2, "handbook.pdf")]), [NODES.c]: stated("no_match") };
    const { done, llm } = await ask(weakOnly);
    expect(done.answer).toBe(NOT_IN_SOURCES);
    expect(llm.stagePrompts("synthesis")).toHaveLength(0);
  });

  it("with the reranker off are kept when CONTEXT_WEAK_UNJUDGED is keep", async () => {
    const weakOnly = { [NODES.a]: stated("weak", [weak(WEAK_1, "memo.pdf")]), [NODES.b]: stated("weak", [weak(WEAK_2, "handbook.pdf")]), [NODES.c]: stated("no_match") };
    const { done, seen } = await ask(weakOnly, { vars: { CONTEXT_WEAK_UNJUDGED: "keep" } });
    expect(seen).toContain(WEAK_1);
    expect(done.sources).toHaveLength(2);
  });

  it("flagged weak inside a match answer are judged like any weak one; a match inside a weak answer counts as weak", async () => {
    const inMatch = await ask({
      [NODES.a]: stated("match", [weak(WEAK_1, "memo.pdf", { match: "weak" }), retrieved(STRONG, 0.9, "q3.pdf", "A", { match: "match" })]),
    }, { rerank: true, low: 0.2, nodes: THREE.slice(0, 1) });
    expect(inMatch.seen).toContain(STRONG);
    expect(inMatch.seen).not.toContain(WEAK_1);
    const inWeak = await ask({
      [NODES.a]: stated("weak", [retrieved("Weak lead: flagged match, answer weak.", 0.4, "x.pdf", "A", { match: "match" }), weak(WEAK_2, "handbook.pdf")]),
    }, { rerank: true, low: 0.2, nodes: THREE.slice(0, 1) });
    expect(inWeak.done.answer).toBe(NOT_IN_SOURCES);
    expect(eventsOf("context_weak").at(-1)).toMatchObject({ weak: 2, weakKept: 0, other: 0 });
  });
});

describe("an older node (no match_state, no metadata.match)", () => {
  const old = { [NODES.a]: stated(null, [retrieved("Old node: revenue grew 12%.", 0.2, "q3.pdf")]) };

  it("reaches the synthesis with the reranker off, as before", async () => {
    const { done, seen } = await ask(old, { nodes: THREE.slice(0, 1) });
    expect(seen).toContain("Old node: revenue grew 12%.");
    expect(done.sources).toHaveLength(1);
    expect(eventsOf("context_weak")).toEqual([]);
  });

  it("reaches the synthesis with the reranker on, whatever it scores", async () => {
    const llm = new FakeLLM({ rewrite: rewriteReply() }, { rerank: true, rerankScore: () => 0.01 });
    const t = new FakeTransport(() => [retrieved("Old node: revenue grew 12%.", 0.2, "q3.pdf"), retrieved("Old node: costs fell.", 0.1, "costs.pdf")]);
    const done = await pipelineFor(llm).run(t.session(THREE.slice(0, 1), { prompt: QUESTION }));
    expect(done.sources).toHaveLength(2);
    expect(llm.stagePrompts("synthesis")).toHaveLength(1);
  });

  it("an empty answer from it is the old no-results answer, not the refusal", async () => {
    const { done, llm } = await ask({ [NODES.a]: stated(null) }, { nodes: THREE.slice(0, 1) });
    expect(done.answer).toBe("Revenue grew [1].");
    expect(llm.stagePrompts("synthesis")).toHaveLength(1);
    expect(eventsOf("pipeline_nothing_answers")).toEqual([]);
  });
});

describe("sources a node sends", () => {
  it("are cut to <folder>/<path> before any prompt, citation or log", async () => {
    const absolute: RetrievedChunk = { ...retrieved("The plan sets the Q3 targets.", 0.9, "/home/alice/Projects/q3/plan.pdf", "A", { path: "q3/plan.pdf" }), chunk_id: "c1" };
    const relative: RetrievedChunk = { ...retrieved("The budget sets the Q3 spend.", 0.8, "Projects/q3/budget.pdf", "A", { path: "q3/budget.pdf" }), chunk_id: "c2" };
    const { done, llm } = await ask({ [NODES.a]: stated("match", [absolute, relative]) }, { nodes: THREE.slice(0, 1) });
    expect(done.sources.map((s) => s.source).sort()).toEqual(["Projects/q3/budget.pdf", "Projects/q3/plan.pdf"]);
    const everything = llm.prompts.map(([, p]) => p.messages.map((m) => m.content).join("\n")).join("\n");
    expect(everything).not.toContain("/home/alice");
    expect(everything.toLowerCase()).not.toContain("alice");
    expect(everything).toContain('source="Projects/q3/plan.pdf"');
  });

  it("names from an older node are cut to file names, relative ones pass unchanged", async () => {
    const t = new FakeTransport(() => ["/home/alice/Projects/q3/plan.pdf", "Projects/q3/budget.pdf", "C:\\Users\\alice\\Docs\\notes.txt"]);
    const session = t.session(THREE.slice(0, 1), { prompt: QUESTION });
    const answer = await session.retrieve(THREE[0] as SessionNode, { ...search("x"), mode: "sources" }, new AbortController().signal);
    expect(answer.sourceNames).toEqual(["plan.pdf", "Projects/q3/budget.pdf", "notes.txt"]);
  });
});

describe("logs", () => {
  it("hold no question, path or chunk text, only counts and codes", async () => {
    const MARKERS = ["zebrafruit", "secretfolder", "mkchunktext", "alice", "mkweaktext"];
    const question = "What did zebrafruit cost last quarter?";
    const hit = retrieved("MKCHUNKTEXT revenue zebrafruit", 0.9, "/home/alice/secretfolder/plan.pdf", "A", { path: "secretfolder/plan.pdf" });
    const weakHit = retrieved("Weak lead MKWEAKTEXT", 0.3, "secretfolder/memo.pdf");
    const run = async (answers: Record<string, ReturnType<typeof stated>>, o: { rerank: boolean; low: number }) => {
      const llm = new FakeLLM({ rewrite: rewriteReply() }, { rerank: o.rerank, rerankScore: scoreOf(o.low) });
      const t = new FakeTransport((node) => answers[node.nodeId] ?? stated(null));
      await pipelineFor(llm).run(t.session(THREE, { prompt: question }));
    };
    await run({ [NODES.a]: stated("match", [hit]), [NODES.b]: stated("weak", [weakHit]), [NODES.c]: stated("no_match") }, { rerank: true, low: 0.7 });
    await run({ [NODES.a]: stated("weak", [weakHit]), [NODES.b]: stated("weak", [{ ...weakHit, chunk_id: "w2", text: "Weak lead MKWEAKTEXT two" }]), [NODES.c]: stated("no_match") }, { rerank: true, low: 0.1 });
    await run({ [NODES.a]: stated("no_match"), [NODES.b]: stated("no_match"), [NODES.c]: stated("no_match") }, { rerank: false, low: 0 });

    const lines = logs.mock.calls.map((c) => String(c[0]));
    expect(lines.length).toBeGreaterThan(0);
    for (const line of lines) for (const m of MARKERS) expect(line.toLowerCase()).not.toContain(m);
    expect(eventsOf("pipeline_nothing_answers").map((e) => e["reason"])).toEqual(["weak_rejected", "no_match"]);
    for (const e of [...eventsOf("context_weak"), ...eventsOf("pipeline_nothing_answers")]) {
      for (const [k, v] of Object.entries(e)) {
        if (k === "event") continue;
        expect(typeof v === "string" ? ["session_id", "reason"] : ["weak", "weakKept", "other", "reranked"]).toContain(k);
      }
    }
  });
});
