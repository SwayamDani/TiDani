// How much fits in the answer's context (orchestrator/src/pipeline/budget.py).
//
// The synthesis model's context, minus the tokens kept for the answer, minus the system
// prompt and the question, is shared by the conversation so far and the retrieved documents.
// History takes the newest turns that fit in at most HISTORY_SHARE of it; documents take the rest.
//
// Documents are packed in rank order, as the escaped blocks the model will see, and one that
// does not fit is **skipped**, not the end of packing: a long chunk at rank 3 no longer
// starves ranks 4 to 20. They are counted a window at a time, and counting stops once the
// budget is spent (every block costs at least one token): the same packing as counting them
// all, with fewer calls to /tokenize.

import type { LLM, TokenCounter } from "./llm.ts";
import { log } from "./log.ts";
import { block, type Message } from "./prompts.ts";
import type { Chunk, Turn } from "./session.ts";

export const HISTORY_SHARE = 0.4;
/** Used, with a warning, when neither LLM_CONTEXT_TOKENS nor the server says. */
export const FALLBACK_CONTEXT_TOKENS = 8192;
/** Chat-format overhead per message. */
export const MESSAGE_OVERHEAD = 8;
const PACK_WINDOW = 32;

export interface Budget {
  readonly history: readonly Message[];
  readonly contextTokens: number;
}

export async function contextLength(llm: LLM, configured: number, signal: AbortSignal): Promise<number> {
  if (configured) return configured;
  const length = await llm.contextLength("synthesis", signal);
  if (length) return length;
  log("budget_context_length_unknown", { tokens: FALLBACK_CONTEXT_TOKENS });
  return FALLBACK_CONTEXT_TOKENS;
}

export async function plan(
  counter: TokenCounter,
  o: { maxContext: number; reserve: number; system: string; question: string; turns: readonly Turn[] },
  signal: AbortSignal,
): Promise<Budget> {
  const fixed = await counter.count([o.system, o.question], signal);
  const available = Math.max(0, o.maxContext - o.reserve - fixed.reduce((a, b) => a + b, 0) - 3 * MESSAGE_OVERHEAD);
  const historyCap = Math.floor(available * HISTORY_SHARE);
  const costs = await counter.count(o.turns.map((t) => t.content), signal);
  const kept: Message[] = [];
  let used = 0;
  for (let i = o.turns.length - 1; i >= 0; i--) {
    const turn = o.turns[i];
    const cost = costs[i] ?? 0;
    if (turn === undefined || used + cost + MESSAGE_OVERHEAD > historyCap) break;
    kept.push({ role: turn.role, content: turn.content });
    used += cost + MESSAGE_OVERHEAD;
  }
  return { history: kept.reverse(), contextTokens: available - used };
}

/** A chunk as the answer prompt will show it, for counting. */
export function rendered(chunk: Chunk): string {
  return block("document", chunk.text, { id: "000", source: chunk.source, node: chunk.nodeName });
}

export async function pack(counter: TokenCounter, chunks: readonly Chunk[], budget: number, signal: AbortSignal): Promise<Chunk[]> {
  const packed: Chunk[] = [];
  let used = 0;
  for (let start = 0; start < chunks.length && used < budget; start += PACK_WINDOW) {
    const window = chunks.slice(start, start + PACK_WINDOW);
    const costs = await counter.count(window.map(rendered), signal);
    window.forEach((chunk, i) => {
      const cost = costs[i] ?? 0;
      if (used + cost > budget) return;
      packed.push(chunk);
      used += cost;
    });
  }
  return packed;
}
