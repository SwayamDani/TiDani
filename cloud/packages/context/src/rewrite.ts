// Query analysis for retrieval (orchestrator/src/pipeline/rewrite.py, REMEDIATION_PLAN.md P7.5).
//
// The rewrite turns the question into what the nodes search:
//
// - a **short** question (at most MAX_QUERY_CHARS) becomes one query, the question with its
//   spelling and grammar corrected. It runs at the same time as a first search of the
//   question exactly as typed;
// - a **long** one is condensed into at most MAX_SEARCH_QUERIES queries, one per thing asked.
//   Nothing searches the long prompt itself: a node's work per search has a ceiling however
//   long the prompt is.
//
// Code, not the model, guarantees the limits: every query fits, and any phrase the person
// quoted survives verbatim in some query (fit). If the rewrite is unavailable, a long prompt is
// searched by its end, where the question usually is (tail). The answer never sees the rewrite.

import { COVERAGE_CUES, COVERAGE_TAIL_CHARS } from "@swarm/contracts";
import type { LLM } from "./llm.ts";
import { MAX_ENTITIES, MAX_ENTITY_CHARS, MAX_QUERY_CHARS, MAX_SEARCH_QUERIES } from "./limits.ts";
import { type PreviousTurn, rewrite as rewritePrompt } from "./prompts.ts";
import type { QueryType, Turn, Vertical } from "./session.ts";
import { cut, length, slice, SPACE, squash, strip, WORD } from "./text.ts";

export const ALL_VERTICALS: readonly Vertical[] = ["text", "code", "tabular"];
const QUERY_TYPES: readonly QueryType[] = ["search", "broad", "keyword", "aggregate"];
const FENCE = /```(?:json)?\s*([\s\S]*?)```/;
// A quoted phrase: "...", “...”, `...`, or '...' where the quotes are not an apostrophe (no
// letter or digit right outside them: "don't" and "users'" are not quotes).
const QUOTED = new RegExp(`"[^"\\n]+"|“[^”\\n]+”|\`[^\`\\n]+\`|(?<![${WORD}'])'[^'\\n]+'(?![${WORD}])`, "gu");
const SENTENCE_END = new RegExp(`[.!?][${SPACE}]+|\\n`, "gu");
// Room for up to three queries and the rest of the JSON.
export const MAX_REWRITE_TOKENS = 1_200;

/** The quoted phrases in `text`, quotes included. */
export function quoted(text: string): string[] {
  return Array.from(text.matchAll(QUOTED), (m) => m[0]);
}

/** `text` cut to `limit` characters at a word boundary. */
export function trim(text: string, limit = MAX_QUERY_CHARS): string {
  const squashed = squash(text);
  if (length(squashed) <= limit) return squashed;
  const window = cut(squashed, limit + 1);
  const space = window.lastIndexOf(" ");
  // Python's rsplit kept the whole window (one character over) when it held no space.
  return space > 0 ? window.slice(0, space) : cut(squashed, limit);
}

/**
 * The end of `text`, at most `limit` characters, starting at a sentence where possible.
 * The question in a long prompt is usually at its end, after the pasted context.
 */
export function tail(text: string, limit = MAX_QUERY_CHARS): string {
  const stripped = strip(text);
  if (length(stripped) <= limit) return stripped;
  const window = slice(stripped, -limit);
  for (const m of window.matchAll(SENTENCE_END)) {
    const end = m.index + m[0].length;
    if (length(window.slice(0, end)) <= Math.floor((limit * 2) / 3)) return squash(window.slice(end));
    break; // the first sentence end is the one Python took, if it was early enough
  }
  const firstSpace = window.indexOf(" ");
  return firstSpace >= 0 ? squash(window.slice(firstSpace + 1)) : window;
}

/**
 * At most MAX_SEARCH_QUERIES queries that each fit, with every quoted phrase kept verbatim.
 *
 * A quoted phrase missing from every query is appended to the first query with room, or
 * becomes a query of its own; one that fits nowhere is dropped and logged (the answer still
 * sees it: it reads the whole prompt).
 */
export function fit(queries: readonly string[], question: string): string[] {
  const trimmed = queries.filter((q) => strip(q) !== "").map((q) => trim(q)).slice(0, MAX_SEARCH_QUERIES);
  const kept = trimmed.length > 0 ? trimmed : [tail(question)];
  let dropped = 0;
  for (const span of quoted(question)) {
    const inner = slice(span, 1, -1);
    if (kept.some((q) => q.includes(inner))) continue;
    const room = kept.findIndex((q) => length(q) + 1 + length(span) <= MAX_QUERY_CHARS);
    if (room >= 0) kept[room] = `${kept[room] ?? ""} ${span}`;
    else if (kept.length < MAX_SEARCH_QUERIES && length(span) <= MAX_QUERY_CHARS) kept.push(span);
    else dropped++;
  }
  if (dropped > 0) console.log(JSON.stringify({ event: "rewrite_quotes_dropped", count: dropped }));
  return kept;
}

/** What the rewrite model decided, validated; anything unusable falls back to the defaults. */
export interface Rewrite {
  readonly queries: readonly string[];
  readonly verticals: readonly Vertical[];
  readonly queryType: QueryType;
  /** What the model said, before any rule: a prior for classify.ts, never the decider. Null: the rewrite was unavailable. */
  readonly modelLabel: QueryType | null;
  readonly intent: string;
  readonly entities: Readonly<Record<string, string>>;
  /** True when the rewrite was unavailable and these are the defaults. */
  readonly fallback: boolean;
  /** True when a coverage cue (below) made the question broad and the model had said otherwise. */
  readonly forcedBroad: boolean;
}

// --- coverage cues ------------------------------------------------------------------------
//
// A question that asks for *everything* in the documents is broad, whatever the small rewrite
// model labelled it: code, not the model, decides. The cue table lives in @swarm/contracts
// (the control worker reads it too: such a question gets the long deadline before this pipeline runs).
export { COVERAGE_CUES };

/** The cue group that makes `question` a coverage question, or null. A long prompt is judged by its last COVERAGE_TAIL_CHARS. */
export function coverageCue(question: string): string | null {
  const text = length(question) <= MAX_QUERY_CHARS ? question : slice(strip(question), -COVERAGE_TAIL_CHARS);
  return COVERAGE_CUES.find(([, pattern]) => pattern.test(text))?.[0] ?? null;
}

/**
 * `r` with code, not the model, deciding "broad". A coverage cue makes a question broad (a model's
 * "aggregate" stands); without one a model's "broad" is a plain search. The small model labelled
 * plain fact questions broad (20 of 75 in the realpdf replay), which sent them through the survey
 * and the per-document map for tens of seconds.
 */
export function withCues(r: Rewrite, question: string): Rewrite {
  if (coverageCue(question) !== null) {
    if (r.queryType === "broad" || r.queryType === "aggregate") return r;
    return { ...r, queryType: "broad", forcedBroad: true };
  }
  return r.queryType === "broad" ? { ...r, queryType: "search" } : r;
}

/** No analysis: search the question as asked (a long one by its end), everywhere. */
export function rewriteOf(question: string): Rewrite {
  return withCues({
    queries: fit([], question), verticals: ALL_VERTICALS, queryType: "search", modelLabel: null, intent: "general", entities: {}, fallback: true, forcedBroad: false,
  }, question);
}

/** The main search: the first query. */
export function mainQuery(r: Rewrite): string {
  return r.queries[0] ?? "";
}

/** File kinds no rewrite may leave out: observed failures came from a rewrite that dropped them. */
const ALWAYS_SEARCHED: readonly Vertical[] = ["code", "tabular"];

/**
 * The file kinds to search: the rewrite's own, in its order (it may rank them), plus spreadsheets
 * and code if it left them out. Only text may be dropped.
 */
export function searched(r: Rewrite): Vertical[] {
  const kinds = [...new Set(r.verticals)];
  return [...kinds, ...ALWAYS_SEARCHED.filter((v) => !kinds.includes(v))];
}

/** Whether searching these queries could find what searching the question as typed did not. */
export function narrows(r: Rewrite, question: string): boolean {
  if (length(question) > MAX_QUERY_CHARS) return true; // the question as typed was never searched
  const same = r.queries.length === 1 && squash(r.queries[0] ?? "").toLowerCase() === squash(question).toLowerCase();
  return !same || r.queryType !== "search" || r.verticals.length < ALL_VERTICALS.length;
}

/** Python's `str(value)` for what JSON can hold. */
function pyStr(value: unknown): string {
  if (typeof value === "string") return value;
  if (value === null) return "None";
  if (typeof value === "boolean") return value ? "True" : "False";
  if (typeof value === "number") return String(value);
  return JSON.stringify(value);
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** The model's reply as a Rewrite, or the defaults when it can't be used (pydantic's rules). */
export function parse(raw: string, question: string): Rewrite {
  const fenced = FENCE.exec(raw);
  let data: unknown;
  try {
    data = JSON.parse(strip(fenced?.[1] ?? raw));
  } catch {
    return rewriteOf(question);
  }
  if (!isObject(data)) return rewriteOf(question);
  const given = "queries" in data ? data["queries"] : data["query"];
  const queries = typeof given === "string" ? [given] : Array.isArray(given) ? given.map(pyStr) : [];

  const v = data["verticals"];
  const known = (Array.isArray(v) ? v : []).filter((x): x is Vertical => ALL_VERTICALS.includes(x as Vertical));
  const qt = data["query_type"];
  const intent = "intent" in data ? data["intent"] : "general";
  // pydantic refuses an intent that is not a string of at most 200 characters: the whole reply falls back.
  if (typeof intent !== "string" || length(intent) > 200) return rewriteOf(question);
  const e = data["entities"];
  const entities: Record<string, string> = {};
  if (isObject(e)) {
    for (const [k, value] of Object.entries(e).slice(0, MAX_ENTITIES)) entities[cut(k, 100)] = cut(pyStr(value), MAX_ENTITY_CHARS);
  }
  return withCues({
    queries: fit(queries, question),
    verticals: known.length > 0 ? known : ALL_VERTICALS,
    queryType: QUERY_TYPES.includes(qt as QueryType) ? (qt as QueryType) : "search",
    modelLabel: QUERY_TYPES.includes(qt as QueryType) ? (qt as QueryType) : "search",
    intent, entities, fallback: false, forcedBroad: false,
  }, question);
}

/** What the rewrite may see of the previous turn: the question, and only the start of the answer. */
export const MAX_PREVIOUS_QUESTION_CHARS = 500;
export const MAX_PREVIOUS_ANSWER_CHARS = 400;

/** The last user turn and the answer after it, cut to size; undefined on a first turn. */
export function previousTurn(turns: readonly Turn[]): PreviousTurn | undefined {
  const at = turns.findLastIndex((t) => t.role === "user");
  const asked = turns[at];
  if (asked === undefined) return undefined;
  const reply = turns.slice(at + 1).find((t) => t.role === "assistant");
  const question = cut(squash(asked.content), MAX_PREVIOUS_QUESTION_CHARS);
  if (question === "") return undefined;
  return { question, answer: cut(squash(reply?.content ?? ""), MAX_PREVIOUS_ANSWER_CHARS) };
}

export async function analyse(llm: LLM, question: string, signal: AbortSignal, turns: readonly Turn[] = []): Promise<Rewrite> {
  const prompt = rewritePrompt(question, previousTurn(turns));
  return parse(await llm.complete("rewrite", prompt, { maxTokens: MAX_REWRITE_TOKENS, signal }), question);
}
