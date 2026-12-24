// The answer: streamed, to the person's own question, citing numbered documents
// (orchestrator/src/pipeline/answer.py).
//
// Document [n] in the prompt is sources[n - 1], so a citation in the answer points at exactly
// one source reference. Schemas are context, not citable sources.

import type { LLM } from "./llm.ts";
import { answer, type Message, type Rendered } from "./prompts.ts";
import type { Chunk, Session, SourceRef } from "./session.ts";

/** How many of each node's documents the answer cites: only those it names, not all it was given. */
export function citedPerNode(text: string, sources: readonly SourceRef[]): Record<string, number> {
  const cited = new Set(Array.from(text.matchAll(/\[(\d+)\]/g), (m) => Number(m[1])));
  const counts: Record<string, number> = {};
  for (const n of cited) {
    const source = sources[n - 1];
    if (source !== undefined) counts[source.node_id] = (counts[source.node_id] ?? 0) + 1;
  }
  return counts;
}

export function render(
  question: string, documents: readonly Chunk[], schemas: readonly Chunk[], history: readonly Message[], notes: readonly string[] = [],
): Rendered {
  return answer(
    question,
    documents.map((c, i) => ({ number: i + 1, node: c.nodeName, source: c.source, text: c.text })),
    schemas.map((c) => [c.nodeName, c.text] as const),
    history,
    notes,
  );
}

/**
 * Stream the answer to the person token by token; return it whole. Every token also goes into
 * `parts` as it is sent, so a caller whose stage is cut off still has what the person has seen.
 */
export async function stream(
  llm: LLM, session: Session, prompt: Rendered, maxTokens: number, signal: AbortSignal, parts: string[] = [], onToken: () => void = () => undefined,
): Promise<string> {
  for await (const token of llm.stream("synthesis", prompt, { maxTokens, signal })) {
    onToken();
    session.token(token);
    parts.push(token);
  }
  return parts.join("");
}
