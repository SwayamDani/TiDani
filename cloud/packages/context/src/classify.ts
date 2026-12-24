// Question-path classification (SWA-33): which path a question takes, decided from evidence.
//
//     search     a fact, a passage, a keyword: the ordinary retrieve-rerank-answer path
//     document   one or a few named documents, read through (a summary of "the Q3 report", "compare A and B")
//     broad      the whole corpus, surveyed document by document ("summarize everything", a study guide)
//     aggregate  a figure computed over tables (totals, averages, counts)
//
// Wording alone cannot tell "Summarize the Q3 report" (one document) from "Summarize the reports" (the
// corpus), and SWA-6's rule (a coverage cue, else search) had to pick one. This decides from several signals,
// none of them the only rule:
//
//     the rewrite model's label      a prior (three weights), never the decider
//     file-mention resolution        a named file that appears in the first search's hits
//     dispersion of the first search the share of its top hits held by one document, and how many documents it spans
//     scope phrases                  coverage cues (contracts' COVERAGE_CUES), set/scope words, a singular
//                                    "this/the <document noun>", a summarising verb, a comparing verb, figure words
//
// The first search already runs at the same time as the rewrite (pipeline.ts #run), so the dispersion costs no
// retrieval; classification itself is a few regular expressions and a 4x22 dot product (microseconds), so the only
// latency change is on the document path (it reads its documents instead of surveying every one, which is faster
// than a broad question) and on a wrongly "document" question (fewer documents read).
//
// The combination is a multinomial logistic model with fixed weights (WEIGHTS), fitted offline on a labelled
// question set. Nothing here calls a model, and the same evidence always gives the same path.

import { coverageCueOf } from "@swarm/contracts";
import type { QueryType } from "./session.ts";

export type QuestionPath = "search" | "document" | "broad" | "aggregate";
export const PATHS: readonly QuestionPath[] = ["search", "document", "broad", "aggregate"];

/** One ranked hit of the first search: its document (the node's `source`). */
export interface Hit {
  readonly source: string;
}

export interface Evidence {
  readonly question: string;
  /** The rewrite model's own label; null when the rewrite was unavailable. */
  readonly modelLabel: QueryType | null;
  /** File names the question mentions (mentions.ts). */
  readonly mentions: readonly string[];
  /** The first search's hits, best first, every node's list merged by the caller (empty when there was none). */
  readonly hits: readonly Hit[];
  /** True when there is an earlier turn. */
  readonly hasPreviousTurn: boolean;
}

/** How many of the first search's best hits dispersion looks at. */
export const DISPERSION_TOP = 10;

const SET_SCOPE = /\b(?:all|every|each|entire|whole|across|throughout|folders?|director(?:y|ies)|workspace|everything|between\s+(?:\d{4}|jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)\w*\s+and|from\s+\d{4}\s+(?:to|until|through)|last\s+(?:week|month|quarter|year)|in\s+(?:19|20)\d{2})\b/i;
const FIGURE_STRONG = /\b(?:total|sum|average|mean|median|count|in\s+total|combined|altogether|per\s+(?!cent|centage)[a-z]+|by\s+(?:department|region|category|quarter|month|country|customer|product))\b/i;
// "how many" is a lookup as often as a count ("how many parameters does it have"): its own, weaker, feature.
const HOW_MANY = /\b(?:how\s+many|number\s+of)\b/i;
const SUMMARY_VERB = /\b(?:summar(?:y|ie?s|i[sz]e|i[sz]ing)|overview|outline|recap|digest|key\s+points|main\s+points|walk\s+me\s+through|describe\s+(?:the|this)|tl;?dr|what\s+is\s+(?:the|this)\s+\w+\s+about)\b/i;
const COMPARE_VERB = /\b(?:compare|contrast|differences?\s+between|versus|vs\.?|how\s+does\s+.+\s+differ)\b/i;
const SINGULAR_DOC = /\b(?:this|that|the|my|our)\s+(?:[\w'-]+\s+){0,3}?(?:document|doc|file|report|paper|contract|memo|deck|presentation|spreadsheet|lecture|chapter|handbook|policy|minutes|agreement|proposal|plan|article|manual|brochure|invoice|slides?)\b(?!s)/i;
const PLURAL_DOCS = /\b(?:documents|docs|files|reports|papers|contracts|lectures|chapters|memos|decks|presentations|spreadsheets|notes|slides|articles|manuals|invoices)\b/i;
const REFERS_BACK = /\b(?:it|that|those|them|these|this|the\s+same|also|again|previous|above|earlier)\b/i;

/** Feature names, in WEIGHTS' column order. */
export const FEATURES = [
  "bias", "model_broad", "model_aggregate", "model_keyword", "model_none",
  "cue", "set_scope", "figure_strong", "how_many", "summary_verb", "compare_verb", "singular_doc", "plural_docs",
  "mention_resolved", "mention_pair_resolved", "mention_unresolved",
  "top_share", "spread", "no_hits",
  "summary_x_top_share", "summary_x_spread", "summary_x_cue", "compare_x_top_share",
  "follow_up",
] as const;
export type Feature = (typeof FEATURES)[number];

const base = (source: string): string => (source.split(/[\\/]/).filter(Boolean).at(-1) ?? source).toLowerCase();

/** Documents of `hits` in order of first appearance, with the count of top hits each holds. */
function shares(hits: readonly Hit[]): [string, number][] {
  const counts = new Map<string, number>();
  for (const h of hits.slice(0, DISPERSION_TOP)) counts.set(h.source, (counts.get(h.source) ?? 0) + 1);
  return [...counts].sort((a, b) => b[1] - a[1]);
}

/** The mentions that name a document in the first search's hits (compared by file name, case-insensitively). */
export function resolvedMentions(mentions: readonly string[], hits: readonly Hit[]): string[] {
  const names = new Set(hits.map((h) => base(h.source)));
  return mentions.filter((m) => names.has(base(m)));
}

/** The numbers the model sees; every one is 0 or 1 unless said otherwise. */
export function featuresOf(e: Evidence): Record<Feature, number> {
  const q = e.question;
  const top = shares(e.hits);
  const seen = Math.min(e.hits.length, DISPERSION_TOP);
  // top_share: the best document's count of the top hits / DISPERSION_TOP (1 = all ten in one document). spread: distinct documents / DISPERSION_TOP.
  // Both divide by the full window, not by the hits seen: a search that found one chunk has shown nothing about dispersion.
  const topShare = seen === 0 ? 0 : (top[0]?.[1] ?? 0) / DISPERSION_TOP;
  const spread = seen === 0 ? 0 : top.length / DISPERSION_TOP;
  const resolved = resolvedMentions(e.mentions, e.hits).length;
  const summary = SUMMARY_VERB.test(q) ? 1 : 0;
  const compare = COMPARE_VERB.test(q) ? 1 : 0;
  const cue = coverageCueOf(q) === null ? 0 : 1;
  return {
    bias: 1,
    model_broad: e.modelLabel === "broad" ? 1 : 0,
    model_aggregate: e.modelLabel === "aggregate" ? 1 : 0,
    model_keyword: e.modelLabel === "keyword" ? 1 : 0,
    model_none: e.modelLabel === null ? 1 : 0,
    cue,
    set_scope: SET_SCOPE.test(q) ? 1 : 0,
    figure_strong: FIGURE_STRONG.test(q) ? 1 : 0,
    how_many: HOW_MANY.test(q) ? 1 : 0,
    summary_verb: summary,
    compare_verb: compare,
    singular_doc: SINGULAR_DOC.test(q) ? 1 : 0,
    plural_docs: PLURAL_DOCS.test(q) ? 1 : 0,
    mention_resolved: resolved >= 1 ? 1 : 0,
    mention_pair_resolved: resolved >= 2 ? 1 : 0,
    mention_unresolved: e.mentions.length > 0 && resolved === 0 ? 1 : 0,
    top_share: topShare,
    spread,
    no_hits: seen === 0 ? 1 : 0,
    summary_x_top_share: summary * topShare,
    summary_x_spread: summary * spread,
    summary_x_cue: summary * cue,
    compare_x_top_share: compare * topShare,
    follow_up: e.hasPreviousTurn && REFERS_BACK.test(q) ? 1 : 0,
  };
}

/**
 * Weights, one row per path in PATHS order, columns in FEATURES order. Fitted offline
 * (multinomial logistic regression, L2 0.05, on the training split of a labelled question set). Read a
 * row as how much the feature pushes toward that path (the model reads: no_hits and model_aggregate carry no weight because the set has no case that needs them; the bias is search-heavy because search is the common path).
 */
// WEIGHTS-BEGIN
export const WEIGHTS: readonly (readonly number[])[] = [
  // search
  [2.197, -1.098, 0.000, 0.791, 0.349, -0.941, -0.966, -0.768, 0.526, -0.930, -0.453, -0.433, -1.117, -0.889, -0.811, 1.241, -0.063, 1.175, 0.000, -0.534, -0.472, 0.147, -0.174, -0.482],
  // document
  [-0.438, 0.314, 0.000, -0.505, -0.258, -0.357, -1.269, -1.267, -1.249, 0.939, 1.137, 1.311, -1.340, 1.418, 1.196, -0.922, 1.179, -0.180, 0.000, 0.465, 0.614, 0.271, 0.412, -0.119],
  // broad
  [-2.103, 0.215, 0.000, -0.111, -0.025, 1.319, 2.618, -1.381, -0.955, 0.731, -0.311, -0.630, 2.681, -1.104, -0.127, -0.284, -0.199, 0.854, 0.000, 0.451, 0.284, -0.246, -0.098, 0.690],
  // aggregate
  [0.344, 0.569, 0.000, -0.175, -0.065, -0.022, -0.383, 3.416, 1.678, -0.739, -0.374, -0.247, -0.223, 0.574, -0.258, -0.035, -0.917, -1.850, 0.000, -0.382, -0.427, -0.173, -0.140, -0.089],
];
// WEIGHTS-END

export interface Classified {
  readonly path: QuestionPath;
  /** Softmax probability of the chosen path. */
  readonly confidence: number;
  readonly features: Record<Feature, number>;
}

/** The path with the highest score. A tie goes to the earlier path in PATHS (search first), the cheapest. */
export function classify(e: Evidence, weights: readonly (readonly number[])[] = WEIGHTS): Classified {
  const features = featuresOf(e);
  const x = FEATURES.map((f) => features[f]);
  const scores = weights.map((row) => row.reduce((s, w, i) => s + w * (x[i] ?? 0), 0));
  const max = Math.max(...scores);
  const exp = scores.map((s) => Math.exp(s - max));
  const total = exp.reduce((a, b) => a + b, 0);
  let best = 0;
  exp.forEach((v, i) => { if (v > (exp[best] ?? 0)) best = i; });
  return { path: PATHS[best] ?? "search", confidence: (exp[best] ?? 1) / total, features };
}

/** A document the document path reads: its name and the nodes' hits that named it. */
export function documentTargets(e: Evidence, max = 3): string[] {
  const resolved = resolvedMentions(e.mentions, e.hits);
  if (resolved.length > 0) {
    const byBase = new Map(e.hits.map((h) => [base(h.source), h.source]));
    return [...new Set(resolved.map((m) => byBase.get(base(m)) ?? m))].slice(0, max);
  }
  // Nothing named resolves: the documents holding the first search's top hits, the best one always, others if they hold a fair share.
  const top = shares(e.hits);
  const seen = Math.min(e.hits.length, DISPERSION_TOP);
  return top.filter(([, n], i) => i === 0 || n / Math.max(seen, 1) >= 0.25).slice(0, max).map(([s]) => s);
}

/** The QueryType the rest of the pipeline sees for a path (document reads like broad: the same budgets). */
export function queryTypeOf(path: QuestionPath, modelLabel: QueryType | null): QueryType {
  if (path === "search") return modelLabel === "keyword" ? "keyword" : "search";
  return path === "aggregate" ? "aggregate" : "broad";
}
