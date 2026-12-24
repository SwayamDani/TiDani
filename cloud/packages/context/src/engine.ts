// The context engine (RFC 0001 implementation plan P6.5): what reaches the answer model, and in
// what order, between fusion and the prompt. Each stage is behind a flag (CONTEXT_STAGES) and is
// on only where the eval improves or holds:
//
//     dedupe     a sentence already given by a higher-ranked chunk is not given again; a chunk
//                with nothing new left goes
//     (rerank)   the cross-encoder, when LLM_RERANK_MODEL names one (rerank.ts)
//     cut        reranked chunks scoring below τ × the best go (at least MIN_KEPT stay)
//     cover      each sub-question's best chunk is kept, and first, whatever the cut did
//     mmr        maximal marginal relevance: the next chunk is the most relevant one least like
//                those already chosen (the same document, the same words)
//     compress   a long chunk keeps only its sentences that share a term with the question,
//                with their neighbours: extractive, never reworded
//     budget     the documents get an evidence budget (a share of the context, budgets.ts), not all of it
//     order      the best documents at both ends, the weakest in the middle
//     gate       too little of the question in the evidence: search once more, wider; then say
//                it is not in the sources the person can access, without the model
//     mapreduce  for a broad question, each document reduced to what bears on it, then answered
//                (on for every broad question whatever CONTEXT_STAGES says, with mmr and the survey)
//     citecheck  in deep mode, a citation whose sentence shares nothing with its document goes
//
// Everything here but map-reduce is a pure function of the chunks and the question: no model,
// no network. Only text chunks are cut up; a table's rows and schemas pass unchanged.

import type { Ranked } from "./retrieve.ts";
import type { Chunk } from "./session.ts";

export const CONTEXT_STAGES = [
  "dedupe", "cut", "cover", "mmr", "compress", "budget", "order", "gate", "mapreduce", "citecheck",
] as const;
export type ContextStage = (typeof CONTEXT_STAGES)[number];

export interface ContextOptions {
  readonly stages: ReadonlySet<ContextStage>;
  /** cut: a reranked chunk stays if its score is at least this share of the best one's. */
  readonly cutTau: number;
  /**
   * weak results: a chunk a node flagged "weak" stays only if the reranker scored it at least this.
   * The reranker (bge-reranker-v2-m3 behind /v1/rerank) is assumed to return a sigmoid relevance in
   * [0, 1]; 0.5 is uncalibrated. Any finite number is accepted.
   */
  readonly weakMinScore: number;
  /** weak results with no reranker score (the reranker is off or failed): "drop" them, or "keep" them. */
  readonly weakUnjudged: "drop" | "keep";
  /** budget: the documents' tokens at most; null = a share of the context (budgets.ts). */
  readonly evidenceTokens: number | null;
}

export const DEFAULT_CUT_TAU = 0.3;
export const DEFAULT_WEAK_MIN_SCORE = 0.5;
export const CONTEXT_OFF: ContextOptions = {
  stages: new Set(), cutTau: DEFAULT_CUT_TAU, weakMinScore: DEFAULT_WEAK_MIN_SCORE, weakUnjudged: "drop", evidenceTokens: null,
};

/** The query Worker's CONTEXT_* vars. An unknown stage or a bad number is a misconfiguration: thrown. */
export function contextOptions(vars: object): ContextOptions {
  const env = vars as Record<string, unknown>;
  const text = (name: string) => (typeof env[name] === "string" ? env[name].trim() : "");
  const stages = new Set<ContextStage>();
  for (const name of text("CONTEXT_STAGES").split(",").map((s) => s.trim()).filter(Boolean)) {
    if (!(CONTEXT_STAGES as readonly string[]).includes(name)) throw new RangeError(`CONTEXT_STAGES: no stage ${name}`);
    stages.add(name as ContextStage);
  }
  const number = (name: string, fallback: number, ok: (n: number) => boolean) => {
    if (text(name) === "") return fallback;
    const n = Number(text(name));
    if (!ok(n)) throw new RangeError(`${name}: ${text(name)}`);
    return n;
  };
  const weakUnjudged = text("CONTEXT_WEAK_UNJUDGED") || "drop";
  if (weakUnjudged !== "drop" && weakUnjudged !== "keep") throw new RangeError(`CONTEXT_WEAK_UNJUDGED: ${weakUnjudged}`);
  return {
    stages,
    cutTau: number("CONTEXT_CUT_TAU", DEFAULT_CUT_TAU, (n) => n >= 0 && n <= 1),
    weakMinScore: number("CONTEXT_WEAK_MIN_SCORE", DEFAULT_WEAK_MIN_SCORE, Number.isFinite),
    weakUnjudged,
    evidenceTokens: text("CONTEXT_EVIDENCE_TOKENS") === "" ? null : number("CONTEXT_EVIDENCE_TOKENS", 0, (n) => Number.isInteger(n) && n > 0),
  };
}

// --- Terms and sentences ---------------------------------------------------------------------

const STOPWORDS = new Set([
  "a", "about", "above", "after", "all", "also", "an", "and", "any", "are", "as", "at", "be", "been", "before", "but",
  "by", "can", "could", "did", "do", "does", "each", "every", "for", "from", "had", "has", "have", "how", "i", "if",
  "in", "into", "is", "it", "its", "many", "may", "me", "more", "most", "much", "must", "my", "no", "not", "now", "of",
  "on", "one", "or", "our", "out", "over", "own", "should", "so", "some", "than", "that", "the", "their", "them",
  "then", "there", "these", "they", "this", "those", "to", "under", "until", "up", "us", "was", "we", "were", "what",
  "when", "where", "which", "while", "who", "whom", "why", "will", "with", "would", "you", "your",
]);

/** A word's stem, crudely: lower case, a plural or verb ending off, at most six letters. */
function stem(word: string): string {
  let w = word.toLowerCase();
  if (/^\d/.test(w)) return w;
  for (const suffix of ["ing", "ed", "es", "s"]) {
    if (w.length > suffix.length + 3 && w.endsWith(suffix)) {
      w = w.slice(0, -suffix.length);
      break;
    }
  }
  return w.slice(0, 6);
}

/** The content terms of `text`: stems of its words that are not stopwords. */
export function terms(text: string): Set<string> {
  const out = new Set<string>();
  for (const word of text.match(/[\p{L}\p{N}]+(?:[.'’-][\p{L}\p{N}]+)*/gu) ?? []) {
    const w = word.toLowerCase();
    if (STOPWORDS.has(w) || (w.length < 3 && !/\d/.test(w))) continue;
    out.add(stem(w));
  }
  return out;
}

function overlap(a: ReadonlySet<string>, b: ReadonlySet<string>): number {
  let n = 0;
  for (const t of a) if (b.has(t)) n++;
  return n;
}

function jaccard(a: ReadonlySet<string>, b: ReadonlySet<string>): number {
  const shared = overlap(a, b);
  const union = a.size + b.size - shared;
  return union === 0 ? 0 : shared / union;
}

/** `text` as sentences and lines, each with the separator that followed it: joined, they are `text`. */
export function segments(text: string): { text: string; sep: string }[] {
  const parts = text.split(/(\n+|(?<=[.!?])[ \t]+(?=\S))/);
  const out: { text: string; sep: string }[] = [];
  for (let i = 0; i < parts.length; i += 2) out.push({ text: parts[i] ?? "", sep: parts[i + 1] ?? "" });
  return out;
}

const isText = (c: Chunk): boolean => c.vertical === "text";
const key = (c: Chunk): string => `${c.nodeId}\0${c.chunkId}`;
/** Below this many terms a sentence is a heading or a fragment: never a duplicate, always kept. */
const SENTENCE_TERMS = 4;

// --- dedupe ----------------------------------------------------------------------------------

/** Sentence-level deduplication, best chunk first. */
export function dedupe(chunks: readonly Chunk[]): Chunk[] {
  const seen = new Set<string>();
  const out: Chunk[] = [];
  for (const chunk of chunks) {
    if (!isText(chunk)) {
      out.push(chunk);
      continue;
    }
    const parts = segments(chunk.text);
    const kept: { text: string; sep: string }[] = [];
    let novel = 0;
    let dropped = 0;
    for (const part of parts) {
      const t = [...terms(part.text)].sort();
      if (t.length < SENTENCE_TERMS) {
        kept.push(part);
        continue;
      }
      const k = t.join(" ");
      if (seen.has(k)) {
        dropped++;
        continue;
      }
      seen.add(k);
      novel++;
      kept.push(part);
    }
    if (novel === 0 && dropped > 0) continue; // everything it says was said
    out.push(dropped === 0 ? chunk : { ...chunk, text: kept.map((p) => p.text + p.sep).join("").trim() });
  }
  return out;
}

// --- cut -------------------------------------------------------------------------------------

export const MIN_KEPT = 3;

/** Reranked chunks below τ × the best score go; at least MIN_KEPT stay. Unranked chunks are not cut. */
export function cutBelow(chunks: readonly Chunk[], tau: number, reranked: boolean): Chunk[] {
  if (!reranked || chunks.length <= MIN_KEPT) return [...chunks];
  const best = Math.max(...chunks.map((c) => c.score));
  if (!(best > 0)) return [...chunks];
  return chunks.filter((c, i) => i < MIN_KEPT || c.score >= tau * best);
}

// --- cover -----------------------------------------------------------------------------------

/**
 * Each sub-question's best chunk (every query searched is one: the question as typed, the
 * rewrite's, deep mode's), the first of the best-ranked list it returned, found in `pool`
 * (every chunk before the cut): first and in rank order, then the rest of `chunks`. Returns
 * how many are pinned at the front.
 */
export function cover(chunks: readonly Chunk[], pool: readonly Chunk[], lists: readonly Ranked[]): { chunks: Chunk[]; pinned: number } {
  const byKey = new Map(pool.map((c) => [key(c), c]));
  const rank = new Map(pool.map((c, i) => [key(c), i]));
  const best = new Set<string>();
  for (const query of new Set(lists.map((l) => l.query ?? ""))) {
    let found: string | undefined;
    for (const list of lists) {
      if (list.query !== query) continue;
      const first = list.chunks.find((c) => byKey.has(key(c)));
      if (first && (found === undefined || (rank.get(key(first)) ?? Infinity) < (rank.get(found) ?? Infinity))) found = key(first);
    }
    if (found !== undefined) best.add(found);
  }
  const pinned = [...best].sort((a, b) => (rank.get(a) ?? 0) - (rank.get(b) ?? 0)).map((k) => byKey.get(k) as Chunk);
  const rest = chunks.filter((c) => !best.has(key(c)));
  return { chunks: [...pinned, ...rest], pinned: pinned.length };
}

// --- spread ----------------------------------------------------------------------------------

/**
 * For a broad question: each document's best chunk first (in the order given), then the rest.
 * Packing in this order spends the budget on one chunk of every document before a second of
 * any, so no document is lost to the ones that rank high. Returns how many are at the front.
 */
export function spread(chunks: readonly Chunk[]): { chunks: Chunk[]; pinned: number } {
  const seen = new Set<string>();
  const front: Chunk[] = [];
  const rest: Chunk[] = [];
  for (const c of chunks) {
    const doc = `${c.nodeId}\0${c.source}`;
    if (seen.has(doc)) rest.push(c);
    else {
      seen.add(doc);
      front.push(c);
    }
  }
  return { chunks: [...front, ...rest], pinned: front.length };
}

// --- mmr -------------------------------------------------------------------------------------

export const MMR_LAMBDA = 0.75;
/** Relevance falls by 1/RELEVANCE_SPAN a place: a short list's last chunk is not made irrelevant by its place. */
const RELEVANCE_SPAN = 20;
/** How alike two chunks of one document count, before their words are compared. */
const SAME_SOURCE = 0.5;

/** Maximal marginal relevance over rank-order relevance; the first `pinned` stay where they are. */
export function mmr(chunks: readonly Chunk[], pinned = 0, lambda = MMR_LAMBDA): Chunk[] {
  const n = chunks.length;
  const bags = chunks.map((c) => terms(c.text));
  const chosen: number[] = chunks.slice(0, pinned).map((_, i) => i);
  const left = new Set(chunks.map((_, i) => i).slice(pinned));
  const like = (i: number, j: number) => {
    const a = chunks[i] as Chunk;
    const b = chunks[j] as Chunk;
    const words = jaccard(bags[i] as Set<string>, bags[j] as Set<string>);
    return a.nodeId === b.nodeId && a.source === b.source ? Math.max(words, SAME_SOURCE) : words;
  };
  while (left.size > 0) {
    let pick = -1;
    let bestValue = -Infinity;
    for (const i of left) {
      const relevance = 1 - i / Math.max(n, RELEVANCE_SPAN);
      const redundancy = chosen.length === 0 ? 0 : Math.max(...chosen.map((j) => like(i, j)));
      const value = lambda * relevance - (1 - lambda) * redundancy;
      if (value > bestValue) {
        bestValue = value;
        pick = i;
      }
    }
    chosen.push(pick);
    left.delete(pick);
  }
  return chosen.map((i) => chunks[i] as Chunk);
}

// --- compress --------------------------------------------------------------------------------

/** Chunks shorter than this are kept whole. */
export const COMPRESS_MIN_CHARS = 500;
const GAP = " … ";

/**
 * A long text chunk keeps the sentences sharing a term with the question (and each one's
 * neighbours, and every heading); a chunk with no such sentence is kept whole.
 */
export function compress(chunks: readonly Chunk[], question: ReadonlySet<string>): Chunk[] {
  return chunks.map((chunk) => {
    if (!isText(chunk) || chunk.text.length < COMPRESS_MIN_CHARS) return chunk;
    const parts = segments(chunk.text);
    const hits = parts.map((p) => overlap(terms(p.text), question) > 0);
    if (!hits.some(Boolean)) return chunk;
    const keep = parts.map((p, i) => hits[i] || hits[i - 1] === true || hits[i + 1] === true || p.text.trimStart().startsWith("#"));
    let out = "";
    let gap = false;
    parts.forEach((p, i) => {
      if (keep[i]) {
        out += (gap && out !== "" ? GAP : "") + p.text + p.sep;
        gap = false;
      } else gap = true;
    });
    const text = out.trim();
    return text.length < chunk.text.length ? { ...chunk, text } : chunk;
  });
}

// --- order -----------------------------------------------------------------------------------

/** Best first and second best last, the weakest in the middle: ranks 1, 3, 5, … 6, 4, 2. */
export function edges<T>(items: readonly T[]): T[] {
  const front = items.filter((_, i) => i % 2 === 0);
  const back = items.filter((_, i) => i % 2 === 1).reverse();
  return [...front, ...back];
}

// --- gate ------------------------------------------------------------------------------------

/** Below this share of the question's terms in the evidence, it is searched again, then refused. */
export const GATE_MIN_COVERAGE = 0.5;
export const NOT_IN_SOURCES =
  "That is not in the sources you can access. They may not cover it, or it may be in documents you don't have access to.";

/** The share of the question's content terms that appear anywhere in the evidence. */
export function coverage(question: string, evidence: readonly Chunk[]): number {
  const wanted = terms(question);
  if (wanted.size === 0) return 1;
  const found = new Set<string>();
  for (const c of evidence) for (const t of terms(c.text)) found.add(t);
  return overlap(wanted, found) / wanted.size;
}

// --- citecheck -------------------------------------------------------------------------------

const CITATION = /\s?\[(\d+)\]/g;

/**
 * Citations kept only where they hold: a number past the documents goes, and so does one
 * whose sentence shares no term with the document it names.
 */
export function checkCitations(answer: string, documents: readonly Chunk[]): { text: string; removed: number } {
  const bags = documents.map((d) => terms(d.text));
  let removed = 0;
  const text = segments(answer).map((part) => {
    const said = terms(part.text.replace(CITATION, ""));
    const sentence = part.text.replace(CITATION, (whole, n: string) => {
      const bag = bags[Number(n) - 1];
      if (bag !== undefined && overlap(said, bag) > 0) return whole;
      removed++;
      return "";
    });
    return sentence + part.sep;
  }).join("");
  return { text, removed };
}
