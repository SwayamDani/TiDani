// Rerank with a cross-encoder, or keep the fused order (orchestrator/src/pipeline/rerank.py).
//
// With a rerank endpoint configured (LLM_RERANK_MODEL), the best CANDIDATES fused chunks are
// scored against the person's question and reordered; the budget then truncates. Without one,
// the reciprocal-rank-fusion order stands.

import type { LLM } from "./llm.ts";
import type { Chunk } from "./session.ts";

export const CANDIDATES = 50;

/**
 * Whether rerank() scores `chunks`: with an endpoint, two or more to order, or a lone one a node
 * flagged weak (its score decides whether it is kept at all).
 */
export function willRerank(llm: LLM, chunks: readonly Chunk[]): boolean {
  return llm.enabled("rerank") && (chunks.length >= 2 || chunks[0]?.match === "weak");
}

export async function rerank(llm: LLM, question: string, chunks: readonly Chunk[], signal: AbortSignal): Promise<Chunk[]> {
  if (!willRerank(llm, chunks)) return [...chunks];
  const head = chunks.slice(0, CANDIDATES);
  const scores = await llm.rerank(question, head.map((c) => c.text), signal);
  const at = (i: number) => scores[i] ?? Number.NEGATIVE_INFINITY;
  // Best first; equal scores keep their fused order (Python's stable reverse sort).
  const order = head.map((_, i) => i).sort((a, b) => (at(a) > at(b) ? -1 : at(a) < at(b) ? 1 : 0));
  return [...order.map((i) => ({ ...(head[i] as Chunk), score: at(i) })), ...chunks.slice(CANDIDATES)];
}
