// pipeline.json: the pure stages as orchestrator/ ran them, frozen at its deletion (P6.4).

import { type Clearance, parseClearance } from "@swarm/contracts";
import { vectors } from "@swarm/testing";
import { describe, expect, it } from "vitest";
import { pack, plan, rendered } from "../src/budget.ts";
import { finding } from "../src/deep.ts";
import { fileMentions } from "../src/mentions.ts";
import * as prompts from "../src/prompts.ts";
import { fuse, type Ranked } from "../src/retrieve.ts";
import { fit, narrows, parse, quoted, type Rewrite, rewriteOf, tail, trim } from "../src/rewrite.ts";
import type { Chunk, Turn } from "../src/session.ts";
import { FakeTokens, NODES, signal } from "./fakes.ts";

interface ChunkJson { text: string; source: string; node: "a" | "b"; chunk_id: string; level: string }
interface RewriteJson { queries: string[]; verticals: string[]; query_type: string; intent: string; entities: Record<string, string>; fallback: boolean }
interface Vectors {
  mentions: { prompt: string; mentions: string[] }[];
  quoted: { text: string; spans: string[] }[];
  tail: { text: string; tail: string }[];
  trim: { text: string; limit: number; trimmed: string }[];
  parse: { reply: string; question: string; rewrite: RewriteJson }[];
  fallback: { question: string; rewrite: RewriteJson }[];
  narrows: { rewrite: { queries: string[]; verticals?: string[]; query_type?: string }; question: string; narrows: boolean }[];
  fuse: { lists: ["a" | "b", string[]][]; cap: number; errors?: string[]; fused: ["a" | "b", string, number][] }[];
  blocks: { tag: string; content: string; attributes: Record<string, string>; block: string }[];
  findings: { query: string; chunks: ChunkJson[]; finding: string }[];
  budget: {
    chunks: ChunkJson[]; rendered: string[]; packs: { budget: number; packed: string[] }[];
    turns: Turn[]; plans: { max_context: number; reserve: number; history: prompts.Message[]; context_tokens: number }[];
  };
  prompts: { versions: Record<string, string>; rendered: prompts.Rendered[] };
}

const V = vectors("pipeline") as Vectors;

function chunk(j: ChunkJson, kind?: string): Chunk {
  return {
    text: j.text, score: 0.5, source: j.source, nodeId: NODES[j.node], nodeName: `node-${j.node}`, chunkId: j.chunk_id,
    level: parseClearance(j.level), vertical: "text", metadata: kind === undefined ? {} : { type: kind }, match: null,
  };
}

function asJson(r: Rewrite): RewriteJson {
  return { queries: [...r.queries], verticals: [...r.verticals], query_type: r.queryType, intent: r.intent, entities: { ...r.entities }, fallback: r.fallback };
}

describe("pipeline.json", () => {
  it.each(V.mentions)("mentions in $prompt", ({ prompt, mentions }) => {
    expect(fileMentions(prompt)).toEqual(mentions);
  });

  it.each(V.quoted)("quotes in $text", ({ text, spans }) => {
    expect(quoted(text)).toEqual(spans);
  });

  it.each(V.tail)("the tail of a text", ({ text, tail: expected }) => {
    expect(tail(text)).toBe(expected);
  });

  it.each(V.trim)("trim to $limit", ({ text, limit, trimmed }) => {
    expect(trim(text, limit)).toBe(trimmed);
  });

  it.each(V.parse)("parse $reply", ({ reply, question, rewrite }) => {
    expect(asJson(parse(reply, question))).toEqual(rewrite);
  });

  it.each(V.fallback)("no rewrite", ({ question, rewrite }) => {
    expect(asJson(rewriteOf(question))).toEqual(rewrite);
  });

  it.each(V.narrows)("narrows $question", ({ rewrite, question, narrows: expected }) => {
    const r: Rewrite = {
      queries: rewrite.queries, verticals: (rewrite.verticals ?? ["text", "code", "tabular"]) as Rewrite["verticals"],
      queryType: (rewrite.query_type ?? "search") as Rewrite["queryType"], modelLabel: (rewrite.query_type ?? "search") as Rewrite["queryType"], intent: "general", entities: {}, fallback: false, forcedBroad: false,
    };
    expect(narrows(r, question)).toBe(expected);
  });

  it.each(V.fuse)("fuse", ({ lists, cap, errors, fused }) => {
    const errs = new Set(errors ?? []);
    const ranked: Ranked[] = lists.map(([node, ids]) => ({
      node: { nodeId: NODES[node], name: `node-${node}` }, matchState: null,
      chunks: ids.map((id) => chunk({ text: `text of ${id}`, source: `${id}.pdf`, node, chunk_id: id, level: "A" }, errs.has(id) ? "sql_error" : undefined)),
    }));
    const label = (id: string) => (id === NODES.a ? "a" : "b");
    expect(fuse(ranked, cap).map((c) => [label(c.nodeId), c.chunkId, c.score])).toEqual(fused);
  });

  it.each(V.blocks)("block $tag", ({ tag, content, attributes, block }) => {
    expect(prompts.block(tag, content, attributes)).toBe(block);
  });

  it.each(V.findings)("finding for $query", ({ query, chunks, finding: expected }) => {
    expect(finding(query, chunks.map((c) => chunk(c)))).toBe(expected);
  });

  it("renders a chunk for counting as the answer shows it", () => {
    expect(V.budget.chunks.map((c) => rendered(chunk(c)))).toEqual(V.budget.rendered);
  });

  it.each(V.budget.packs)("packs into $budget", async ({ budget, packed }) => {
    const chunks = V.budget.chunks.map((c) => chunk(c));
    expect((await pack(new FakeTokens(), chunks, budget, signal())).map((c) => c.chunkId)).toEqual(packed);
  });

  it.each(V.budget.plans)("plans $max_context less $reserve", async ({ max_context, reserve, history, context_tokens }) => {
    const turns = V.budget.turns.map((t) => ({ ...t, level: "A" as Clearance }));
    const result = await plan(new FakeTokens(), { maxContext: max_context, reserve, system: "system prompt", question: "q?", turns }, signal());
    expect(result).toEqual({ history, contextTokens: context_tokens });
  });

  // The Python orchestrator's sql_generate and sql_fix prompts (SQL from a flat schema string) were
  // replaced by tabular_sql and tabular_sql_repair over schema cards (RFC 0002 decision 4), so the
  // frozen file's SQL prompts are no longer compared. The answer prompt's refusal rule changed (SWA-11:
  // a refusal no longer lists what the documents cover), so the generated answer vectors are stale until regenerated.
  const SUPERSEDED = new Set(["sql_generate", "sql_fix", "answer"]);

  it("has the Python's prompt versions", () => {
    expect(Object.fromEntries(Object.entries(V.prompts.versions).filter(([name]) => !SUPERSEDED.has(name)))).toEqual({
      deep_next: prompts.DEEP_VERSION, rewrite: prompts.REWRITE_VERSION,
    });
  });

  it("renders every prompt as the Python did", () => {
    expect([
      prompts.rewrite("revnue last quater? é😀"),
      prompts.nextQuery("What is the plan?", ["Search: plan\n- plan.pdf: The board plans."], ["q3.pdf", "plan.pdf"]),
    ]).toEqual(V.prompts.rendered.filter((p) => !SUPERSEDED.has(p.name)));
  });

  it("fits every rewrite it parses", () => {
    for (const { question, rewrite } of V.parse) expect(fit(rewrite.queries, question)).toEqual(rewrite.queries);
  });
});
