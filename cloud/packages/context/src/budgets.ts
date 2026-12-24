// Every size that scales with the question: one table, one pure function.
//
// Nothing here is an absolute number of tokens except the floors. Each size is a share of the
// synthesis model's real context length (budget.contextLength asks the server; 32768 for the
// 4B model, 8192 when nobody can say), so a bigger model gets bigger answers and more evidence
// without a deploy.
//
//                      ordinary / keyword      broad                     aggregate
//   answer ceiling     max(2048, 6% of ctx)    max(4096, 12% of ctx)     same as broad
//   evidence           40% of what is left     65% of what is left       40% of what is left
//   results per node   15                      40                        40
//
// - **answer ceiling** is max_tokens: a limit, not a target. It is also what the prompt
//   reserves, and never more than half the context.
// - **evidence** is a share of (context - answer ceiling - system prompt and question), the
//   context left once budget.plan() has reserved them (history takes its 40% of the same figure). It applies only
//   where the engine's `budget` stage is on (CONTEXT_STAGES), as before.
// - **results per node** is topK of a search; MAX_TOP_K (limits.ts) still caps it.
//
// Overrides win when set: ANSWER_RESERVE_TOKENS (an absolute ceiling for every question) and
// CONTEXT_EVIDENCE_TOKENS (an absolute evidence budget).

import { MAX_TOP_K } from "./limits.ts";
import type { QueryType } from "./session.ts";

export interface BudgetRow {
  readonly answerFloor: number;
  readonly answerShare: number;
  readonly evidenceShare: number;
  readonly topK: number;
}

export const ORDINARY: BudgetRow = { answerFloor: 2048, answerShare: 0.06, evidenceShare: 0.4, topK: 15 };
export const BROAD: BudgetRow = { answerFloor: 4096, answerShare: 0.12, evidenceShare: 0.65, topK: 40 };
export const AGGREGATE: BudgetRow = { ...BROAD, evidenceShare: ORDINARY.evidenceShare };

/** The most of the context the answer may be allowed to take. */
export const MAX_ANSWER_SHARE = 0.5;

export const BUDGET_TABLE: Readonly<Record<QueryType, BudgetRow>> = {
  search: ORDINARY, keyword: ORDINARY, broad: BROAD, aggregate: AGGREGATE,
};

export interface Budgets {
  /** max_tokens of the answer, and the tokens the prompt keeps free for it. */
  readonly answerTokens: number;
  /** The documents' share of what the context has left. */
  readonly evidenceShare: number;
  /** An absolute evidence budget that wins over the share; null = use the share. */
  readonly evidenceTokens: number | null;
  /** Results a search asks of each node. */
  readonly topK: number;
}

export interface Overrides {
  /** ANSWER_RESERVE_TOKENS; 0 or null = proportional. */
  readonly answerTokens?: number | null;
  /** CONTEXT_EVIDENCE_TOKENS; null = proportional. */
  readonly evidenceTokens?: number | null;
}

/** Results a search asks of each node, before the context is known. */
export function topKFor(queryType: QueryType): number {
  return Math.min(BUDGET_TABLE[queryType].topK, MAX_TOP_K);
}

export function budgetsFor(queryType: QueryType, maxContext: number, overrides: Overrides = {}): Budgets {
  const row = BUDGET_TABLE[queryType];
  const proportional = Math.min(Math.max(row.answerFloor, Math.floor(row.answerShare * maxContext)), Math.floor(maxContext * MAX_ANSWER_SHARE));
  const answer = overrides.answerTokens ? overrides.answerTokens : proportional;
  return { answerTokens: answer, evidenceShare: row.evidenceShare, evidenceTokens: overrides.evidenceTokens ?? null, topK: topKFor(queryType) };
}

/** The evidence budget, given the tokens the context has left for it and the history. */
export function evidenceFor(b: Budgets, available: number): number {
  return b.evidenceTokens ?? Math.floor(b.evidenceShare * available);
}
