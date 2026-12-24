// Routing tier 0 (RFC 0001 §10.3): which of a session's eligible nodes a question goes to, from
// signals that cross no device boundary. Pure: RouterDO supplies the candidates and keeps the
// evidence, and randomness comes in as an argument.
//
// Routing only narrows (§10.4): `route` is given the eligible set and returns a subset of it,
// so it can't reach a node without a grant. A band above the asker's level on a node is never
// read: the choice of nodes is visible in `nodes_queried`, and must reveal nothing the asker
// couldn't learn by querying. When in doubt it fails open to every eligible node, which is
// correct because access was already decided.

import { type Clearance, clearanceScore, MAX_NODES_PER_SESSION } from "@swarm/contracts";
import { betaSample, type Random } from "./beta.ts";
import type { Lane } from "./bloom-lane.ts";

/** An embedding: plain numbers, or a typed array (an Int8Array holds a centroid in a quarter of the memory). */
export type Vector = ArrayLike<number>;

export interface StatsBand {
  readonly lo: Clearance;
  readonly hi: Clearance;
  /** Files by type (".pdf", "other"). */
  readonly files: Readonly<Record<string, number>>;
}

/**
 * One band of a node's profile: averaged embeddings of the chunks at these levels, several per
 * band (a k-means codebook). A node is scored by its best centroid, so a small cluster that
 * answers a niche question isn't buried in an average.
 */
export interface ProfileBand {
  /** Unused for scoring: only `hi` decides whether a band is read. */
  readonly lo?: Clearance;
  readonly hi: Clearance;
  readonly centroids: readonly Vector[];
}

export interface Candidate {
  readonly nodeId: string;
  /** The level the asker's grant allows on this node. */
  readonly level: Clearance;
  readonly teams: readonly string[];
  /** Its profile's bands, or none: nodes describe themselves, and may not have yet. */
  readonly profile: readonly ProfileBand[];
  /** The embedding of a person's description of it, or null: optional, and added to the profile. */
  readonly written: readonly number[] | null;
  readonly bands: readonly StatsBand[];
  /** Citations for this (cluster, team): sessions it contributed to, and did not. */
  readonly cited: number;
  readonly missed: number;
  /** P(it answers within the soft deadline), or null if it has no timings yet. */
  readonly onTime: number | null;
}

export interface RouteInput {
  /** The question's embedding, or null if it couldn't be embedded. */
  readonly question: readonly number[] | null;
  readonly askerTeams: readonly string[];
  /** The prompt names a file: nodes resolve names locally, so every eligible node is asked. */
  readonly mentionsSource: boolean;
  /** Embeddings of the teams' written descriptions, by team: those without are described by their nodes. */
  readonly teamDescriptions: ReadonlyMap<string, readonly number[]>;
  /** File types the question implies (`impliedFileTypes`). */
  readonly fileTypes: readonly string[];
  readonly candidates: readonly Candidate[];
  /**
   * How proven routing is, 0..1 (`warmth` in gate.ts): at 0 the route is wide and every cold node
   * is asked, at 1 it is the settled budget. Default 1.
   */
  readonly warmth?: number;
  /** The bloom lane's matches (`bloomLane`): nodes that hold an identifier the question names. */
  readonly gated?: ReadonlyMap<string, Lane>;
}

export interface RouteOptions {
  /** The settled budget is ceil(budgetK * sqrt(n)) of the n nodes online, between minBudget and maxBudget. */
  readonly budgetK: number;
  readonly minBudget: number;
  readonly maxBudget: number;
  /** The share of the rest explored, so a node never queried can still earn evidence. */
  readonly explore: number;
  /** At most this share of the settled budget is explored: a share of a large org would undo the narrowing. */
  readonly exploreShare: number;
  /** More than this share of cold nodes, and routing has too little to go on. */
  readonly maxColdShare: number;
  /** A node with no description and fewer sessions than this is cold. */
  readonly coldBelow: number;
  /** At most this many cold nodes are forced in. */
  readonly maxForcedCold: number;
  /** At most this many gated nodes are forced in, the best-scored first. */
  readonly maxGated: number;
  readonly weights: Readonly<Record<Signal, number>>;
}

/** The share of `desc` that comes from a node's teams: its own content says more. */
const TEAM_SHARE = 0.25;
/** A team's mean is a rough picture: this many centroids are enough, and keep a route within budget. */
const MAX_TEAM_CENTROIDS = 64;
/** Sessions of evidence at which a node's own record counts as much as knowing nothing. */
const EVIDENCE_HALF = 5;

export type Signal = "util" | "desc" | "prior" | "fileTypes" | "latency";

export const MAX_BUDGET = 32;

export const DEFAULTS: RouteOptions = {
  budgetK: 3, minBudget: 3, maxBudget: MAX_BUDGET, explore: 0.1, exploreShare: 0.25, maxColdShare: 0.3, coldBelow: 3, maxForcedCold: 4,
  // The lane usually adds about one node per question and rarely a false one. 4 leaves room for an identifier legitimately held on several computers, and
  // bounds what a common term or a Bloom false positive (about 1% per filter and term) can add
  // beyond the budget. It equals maxForcedCold.
  maxGated: 4,
  // Until the weekly fit (§10.3) has shadow data to fit them to.
  weights: { util: 0.35, desc: 0.35, prior: 0.1, fileTypes: 0.1, latency: 0.1 },
};

/**
 * How many of `n` nodes online a proven route asks: the share shrinks as the org grows (a square
 * root), but a very large org still gets a broad enough net. Never more than there are.
 */
export function settledBudget(n: number, options: RouteOptions = DEFAULTS): number {
  const wanted = Math.min(options.maxBudget, Math.max(options.minBudget, Math.ceil(options.budgetK * Math.sqrt(n))));
  return Math.min(n, wanted);
}

/** The budget at this warmth: half the nodes while nothing is proven, tightening to the settled one. */
export function budgetFor(n: number, warmth: number, options: RouteOptions = DEFAULTS): number {
  const settled = settledBudget(n, options);
  const wide = Math.max(settled, Math.ceil(n / 2));
  const w = Math.min(1, Math.max(0, warmth));
  return Math.min(MAX_NODES_PER_SESSION, Math.round(wide + (settled - wide) * w));
}

export type FullReason = "source_mention" | "no_embedding" | "too_cold" | "within_budget";

export interface Route {
  readonly nodeIds: readonly string[];
  /** Why every eligible node was asked, or null if the set was narrowed. */
  readonly full: FullReason | null;
  /** Every candidate's score, for the shadow record and for `shouldExpand`. */
  readonly scores: ReadonlyMap<string, number>;
  /** The gated candidates, best-scored first and capped: on every route, so evidence can measure the lane's precision. */
  readonly gated: readonly string[];
}

/** A profile's centroid (int8, base64url without padding, as nodes send it), held as an Int8Array: a quarter of the memory of numbers. */
export function decodeCentroid(text: string): Int8Array {
  const raw = atob(text.replace(/-/g, "+").replace(/_/g, "/"));
  return Int8Array.from(raw, (c) => (c.charCodeAt(0) << 24) >> 24);
}

const norms = new WeakMap<Vector, number>();

/** A vector's length, kept: a route compares one question with every centroid in the org. */
function norm(v: Vector): number {
  let n = norms.get(v);
  if (n === undefined) {
    let sum = 0;
    for (let i = 0; i < v.length; i++) sum += (v[i] as number) ** 2;
    n = Math.sqrt(sum);
    norms.set(v, n);
  }
  return n;
}

/** The cosine of two vectors, 0 if they can't be compared. */
export function cosine(a: Vector, b: Vector): number {
  if (a.length !== b.length || a.length === 0) return 0;
  const lengths = norm(a) * norm(b);
  if (lengths === 0) return 0;
  let dot = 0;
  // The hottest loop in a route: both are in bounds, and `??` here costs a third of the budget.
  for (let i = 0; i < a.length; i++) dot += (a[i] as number) * (b[i] as number);
  return dot / lengths;
}

/** How much of what the asker may read on the node is of the types the question implies. */
export function fileTypeMatch(candidate: Candidate, fileTypes: readonly string[]): number {
  if (fileTypes.length === 0) return 0;
  let all = 0, matching = 0;
  for (const band of candidate.bands) {
    // §10.4 rule 2: only bands wholly at or below the asker's level.
    if (clearanceScore(band.hi) > clearanceScore(candidate.level)) continue;
    for (const [type, count] of Object.entries(band.files)) {
      all += count;
      if (fileTypes.includes(type)) matching += count;
    }
  }
  return all === 0 ? 0 : matching / all;
}

/** A prior, never a filter: the asker's own teams first, company nodes between. */
function prior(candidate: Candidate, askerTeams: readonly string[]): number {
  if (candidate.teams.length === 0) return 0.5;
  return candidate.teams.some((t) => askerTeams.includes(t)) ? 1 : 0;
}

/** §10.4 rule 2, the only way a band is read: wholly at or below the asker's level on this node. */
export function readableCentroids(candidate: Candidate): Vector[] {
  const level = clearanceScore(candidate.level);
  return candidate.profile.filter((band) => clearanceScore(band.hi) <= level).flatMap((band) => band.centroids);
}

const isCold = (c: Candidate, options: RouteOptions): boolean =>
  c.written === null && readableCentroids(c).length === 0 && c.cited + c.missed < options.coldBelow;

function mean(vectors: readonly Vector[]): number[] | null {
  const first = vectors[0];
  if (first === undefined) return null;
  return Array.from(first, (_, i) => vectors.reduce((sum, v) => sum + (v[i] ?? 0), 0) / vectors.length);
}

/** What each team is about for this asker: its written description, or else its nodes' readable bands. */
function teamVectors(input: RouteInput): Map<string, readonly number[]> {
  const readable = new Map<string, Vector[]>();
  for (const c of input.candidates) {
    if (c.teams.length === 0) continue;
    const centroids = readableCentroids(c);
    for (const team of c.teams) {
      const held = readable.get(team) ?? [];
      readable.set(team, held);
      for (const centroid of centroids) if (held.length < MAX_TEAM_CENTROIDS) held.push(centroid);
    }
  }
  const out = new Map<string, readonly number[]>();
  for (const [team, vectors] of readable) {
    const vector = input.teamDescriptions.get(team) ?? mean(vectors);
    if (vector !== null) out.set(team, vector);
  }
  return out;
}

function described(c: Candidate, question: readonly number[], teams: ReadonlyMap<string, readonly number[]>): number {
  const closest = (vectors: readonly Vector[]) => vectors.reduce((best, v) => Math.max(best, cosine(question, v)), 0);
  const own = closest(c.written === null ? readableCentroids(c) : [...readableCentroids(c), c.written]);
  const team = closest(c.teams.map((t) => teams.get(t)).filter((v) => v !== undefined));
  return c.teams.length === 0 ? own : (1 - TEAM_SHARE) * own + TEAM_SHARE * team;
}

/**
 * The Thompson draw, counted as far as there is evidence for it. A node nobody has seen scores
 * a prior from how close it is to the question (0.25 to 0.75) rather than a uniform draw, which
 * would swamp every other signal: finding out about it is what exploration's places are for.
 */
function utility(c: Candidate, close: number, random: Random): number {
  const prior0 = 0.25 + 0.5 * close;
  const seen = c.cited + c.missed;
  if (seen === 0) return prior0;
  const trust = seen / (seen + EVIDENCE_HALF);
  return trust * betaSample(1 + c.cited, 1 + c.missed, random) + (1 - trust) * prior0;
}

/** How close each node is to the question, across the candidates: cosines bunch, and only their order means anything. */
function closeness(input: RouteInput, teams: ReadonlyMap<string, readonly number[]>): Map<string, number> {
  const { question, candidates } = input;
  if (question === null) return new Map();
  const raw = candidates.map((c) => described(c, question, teams));
  const low = Math.min(...raw), high = Math.max(...raw);
  return new Map(candidates.map((c, i) => [c.nodeId, high > low ? ((raw[i] ?? low) - low) / (high - low) : 0]));
}

function score(c: Candidate, input: RouteInput, close: ReadonlyMap<string, number>, options: RouteOptions, random: Random): number {
  const w = options.weights;
  const closeness = close.get(c.nodeId) ?? 0;
  return w.util * utility(c, closeness, random)
    + w.desc * closeness
    + w.prior * prior(c, input.askerTeams)
    + w.fileTypes * fileTypeMatch(c, input.fileTypes)
    + w.latency * (c.onTime ?? 0.5);
}

function ranked(candidates: readonly Candidate[], scores: ReadonlyMap<string, number>): string[] {
  return candidates.map((c) => c.nodeId).sort((a, b) => (scores.get(b) ?? 0) - (scores.get(a) ?? 0) || a.localeCompare(b));
}

/** The nodes a question goes to: always a subset of `input.candidates`, at most MAX_NODES_PER_SESSION. */
export function route(input: RouteInput, options: RouteOptions = DEFAULTS, random: Random = Math.random): Route {
  const { candidates } = input;
  const close = closeness(input, teamVectors(input));
  const scores = new Map(candidates.map((c) => [c.nodeId, score(c, input, close, options, random)]));
  const order = ranked(candidates, scores);
  const eligible = new Set(candidates.map((c) => c.nodeId));
  const gated = order.filter((nodeId) => input.gated?.has(nodeId) === true && eligible.has(nodeId)).slice(0, options.maxGated);
  const everyone = (full: FullReason): Route => ({ nodeIds: order.slice(0, MAX_NODES_PER_SESSION), full, scores, gated });

  if (input.mentionsSource) return everyone("source_mention");
  if (input.question === null) return everyone("no_embedding");
  const warmth = input.warmth ?? 1;
  const budget = budgetFor(candidates.length, warmth, options);
  if (candidates.length <= budget) return everyone("within_budget");
  const cold = candidates.filter((c) => isCold(c, options));
  if (cold.length > candidates.length * options.maxColdShare) return everyone("too_cold");

  // Until routing has proven itself, a node it can't judge is asked every time.
  const chosen = new Set(ranked(cold, scores).slice(0, warmth < 1 ? cold.length : options.maxForcedCold));
  // Gated nodes hold an identifier the question names: like cold ones they come on top of the budget.
  for (const nodeId of gated) chosen.add(nodeId);
  const wanted = chosen.size + budget;
  for (const nodeId of order) {
    if (chosen.size >= wanted) break;
    chosen.add(nodeId);
  }
  const rest = order.filter((nodeId) => !chosen.has(nodeId));
  for (let n = Math.min(Math.ceil(rest.length * options.explore), Math.ceil(settledBudget(candidates.length, options) * options.exploreShare)); n > 0 && rest.length > 0; n--) {
    const [picked] = rest.splice(Math.floor(random() * rest.length), 1);
    if (picked !== undefined) chosen.add(picked);
  }
  return { nodeIds: [...chosen].slice(0, MAX_NODES_PER_SESSION), full: null, scores, gated };
}

/** §10.3: ask the next nodes when the best answer is weak, or the scores say nothing. */
export function shouldExpand(topRerank: number | null, scores: ReadonlyMap<string, number>, tau = 0.3, eta = 0.95): boolean {
  if (topRerank !== null && topRerank < tau) return true;
  const values = [...scores.values()].filter((v) => v > 0);
  const total = values.reduce((sum, v) => sum + v, 0);
  if (values.length < 2 || total === 0) return false;
  const entropy = -values.reduce((sum, v) => sum + (v / total) * Math.log(v / total), 0);
  return entropy / Math.log(values.length) > eta;
}

const IMPLIED: readonly (readonly [RegExp, readonly string[]])[] = [
  [/\b(spreadsheets?|excel|xlsx?)\b/i, [".xlsx", ".xls", ".csv"]],
  [/\bcsvs?\b/i, [".csv"]],
  [/\bpdfs?\b/i, [".pdf"]],
  [/\b(slides?|deck|powerpoint|pptx?)\b/i, [".pptx", ".ppt"]],
  [/\b(word doc(ument)?s?|docx?)\b/i, [".docx", ".doc"]],
];

/** Whether the prompt names a file: nodes resolve names locally, so every eligible node is asked. */
export function mentionsFile(prompt: string): boolean {
  return /[\w-]\.[a-z0-9]{1,5}\b/i.test(prompt);
}

export function impliedFileTypes(prompt: string): string[] {
  return [...new Set(IMPLIED.flatMap(([pattern, types]) => (pattern.test(prompt) ? types : [])))];
}
