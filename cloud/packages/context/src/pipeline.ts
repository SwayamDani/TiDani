// The query pipeline: one question in, its answer out (orchestrator/src/pipeline/__init__.py,
// ported into QueryDO at RFC 0001 plan P6.1).
//
//     ┌ rewrite (analysis, for retrieval only) ┐   at the same time
//     └ retrieve: the person's words, every vertical, file mentions ┘
//     tabular: SQL on every node with tables (or full schemas for a broad question)
//     retrieve again, narrowed by the rewrite, when it could find more
//     deep mode: follow-up searches, bounded by hops, tokens and the deadline
//     fuse (reciprocal rank, per-node cap) → rerank (cross-encoder, optional) → pack into the budget,
//       through the context engine's stages that are on (engine.ts, CONTEXT_STAGES)
//     answer: the person's own question, over numbered documents, streamed
//
// Every stage runs under StageRunner: its own timeout and the question's deadline. A failure
// the answer can do without is logged and skipped; one it cannot ends the question with a
// code, never with text. Everything about access was decided before: the pipeline searches
// exactly the session's nodes and sees exactly its turns, under the content ceiling the
// Session applies, and keeps nothing once it returns.

import { clearanceScore, HARD_CEILING_MS, parseClearance, type relayProtocolV2 } from "@swarm/contracts";
import * as answer from "./answer.ts";
import * as budget from "./budget.ts";
import { BROAD, budgetsFor, evidenceFor, topKFor } from "./budgets.ts";
import { classify, documentTargets, type Evidence, type QuestionPath, queryTypeOf } from "./classify.ts";
import * as deep from "./deep.ts";
import {
  checkCitations, compress, CONTEXT_OFF, type ContextOptions, coverage, cover, cutBelow, dedupe, edges, GATE_MIN_COVERAGE, mmr,
  NOT_IN_SOURCES, spread, terms,
} from "./engine.ts";
import { LLMStalled, SessionFailure } from "./errors.ts";
import type { LLM, TokenCounter } from "./llm.ts";
import { MAX_ANSWER_CHARS, MAX_PROMPT_TOKENS, MAX_QUERY_CHARS, MAX_SOURCES_PER_ANSWER, MAX_TURN_CHARS } from "./limits.ts";
import { log } from "./log.ts";
import { fileMentions } from "./mentions.ts";
import { ANSWER_SYSTEM, ANSWER_VERSION, mapDocument, NOTHING, surveyNotes } from "./prompts.ts";
import { CANDIDATES, rerank, willRerank } from "./rerank.ts";
import { everywhere, fanOut, fuse, PER_NODE_CAP, type Ranked, search, SETTLE_MS } from "./retrieve.ts";
import { ALL_VERTICALS, analyse, coverageCue, mainQuery, narrows, type Rewrite, rewriteOf, searched, tail } from "./rewrite.ts";
import { StageRunner } from "./runner.ts";
import { type Chunk, refOf, type RetrieveRequest, type Session, type SessionNode, type SourceRef } from "./session.ts";
import {
  listDocuments, readDocuments, shortName, SURVEY_MAX_SOURCES, SURVEY_READ_MAX_DOCUMENTS, SURVEY_READ_QUERY, type SourceDoc,
} from "./survey.ts";
import * as tabular from "./tabular.ts";
import { cut, length } from "./text.ts";

export const LIMIT_TIMEOUT_MS = 15_000;
/** Characters per token when the tokenizer can't answer: few, so that a long prompt is still refused. */
const CHARS_PER_TOKEN_ESTIMATE = 3;
export const REWRITE_TIMEOUT_MS = 20_000;
/** The tabular stage: cards, SQL and at most two statements a node, all nodes together. */
export const SQL_TIMEOUT_MS = tabular.TABULAR.timeoutMs;
export const RERANK_TIMEOUT_MS = 20_000;
export const RETRIEVE_MARGIN_MS = 5_000;
export const MAP_TIMEOUT_MS = 60_000;
/** Map-reduce runs for a broad question over at least this many documents, and reads at most MAP_MAX. */
export const MAP_MIN_DOCUMENTS = 3;
/**
 * A broad question maps (and the survey reads) only its top documents. The fleet's 24-document survey
 * (about 29 s) found nothing the ordinary search had not in 7 of 7 runs, and the 24 note calls hit their
 * deadline in most runs; the documents past the first few only cost time. Ten cover a course's lectures
 * in two waves of the map's workers; the rest of the folder still reaches the answer through the search.
 */
export const MAP_MAX_DOCUMENTS = SURVEY_READ_MAX_DOCUMENTS;
/** Note calls in flight at once (a single-slot server queues them; a batching one overlaps them). */
export const MAP_CONCURRENCY = 6;
const MAP_ANSWER_TOKENS = 300;
/** One document's chunks, as the map reads them, at most this many characters. */
const MAP_INPUT_CHARS = 6_000;
const MAP_REPLY_CHARS = 2_000;
/** A surveyed document the map found nothing in still gives the answer this much of its best chunk. */
const MAP_EXCERPT_CHARS = 1_200;
/** A survey's notes on one document: up to 10 bullets. */
const SURVEY_NOTES_TOKENS = 350;
/**
 * One deadline for the broad path's own model work (the survey's listing and reading, then the notes
 * map), counted from the start of the survey. The person waits about this long before the answer
 * starts streaming; the answer's reserve comes on top. A slow map is cut at it: the notes already
 * made reach the answer, an excerpt stands in for each document not reached.
 */
export const BROAD_BUDGET_MS = 20_000;
/** The survey's listing and reading, each at most this long (and a share of the time left): 5 + 8 s leave the map 7 s of the budget. */
export const SURVEY_TIMEOUT_MS = 8_000;
export const SURVEY_SOURCES_TIMEOUT_MS = 5_000;
/** The broad-question stages leave this share of the question's time for the answer. */
const BROAD_STAGE_SHARE = 0.4;
/** The answer stage needs this share of the question's whole deadline, and never less than ANSWER_RESERVE_MIN_MS. */
const ANSWER_RESERVE_SHARE = 0.4;
export const ANSWER_RESERVE_MIN_MS = 45_000;
/** The notes map gets at least this long even when the survey used up the broad budget. */
export const MAP_MIN_MS = 3_000;
/** Appended to an answer the deadline cut off after the person had started reading it. */
export const CUT_NOTICE_DEADLINE = "\n\n_This answer was cut short: the question ran out of time._";
/** Appended to an answer whose stream went quiet. */
export const CUT_NOTICE_STALLED = "\n\n_This answer was cut short: the model stopped responding._";
/** A broad question's fusion keeps up to this many chunks a node: the documents are many. */
const BROAD_PER_NODE_CAP = 120;
/** The gate's one wider search: the question as typed, this many results a node. */
export const WIDER_TOP_K = 30;
/** A buffered answer (citecheck) reaches the person in pieces of at most this many characters. */
const PIECE_CHARS = 1_000;

/** The weak chunks of the evidence pool: how many there were, how many stayed, and how many were not weak. */
export interface WeakCounts {
  weak: number;
  weakKept: number;
  other: number;
}

/**
 * Candidates a node flagged weak stay only if the reranker rates them at least `minScore`: the
 * first `judged` chunks of `scored` carry its score. A weak chunk it did not judge stays only when
 * there was no reranking and `unjudged` is "keep". Every other chunk stays, in order.
 */
export function judgeWeak(
  scored: readonly Chunk[], judged: number, reranked: boolean, minScore: number, unjudged: "drop" | "keep",
): { ranked: Chunk[]; counts: WeakCounts } {
  const counts: WeakCounts = { weak: 0, weakKept: 0, other: 0 };
  const ranked = scored.filter((c, i) => {
    if (c.match !== "weak") {
      counts.other++;
      return true;
    }
    counts.weak++;
    const keep = i < judged ? c.score >= minScore : !reranked && unjudged === "keep";
    if (keep) counts.weakKept++;
    return keep;
  });
  return { ranked, counts };
}

/**
 * Why nothing answers when the evidence is empty: every node said "no match", or the only
 * candidates were weak and the reranker turned them all down; null when neither.
 */
export function nothingAnswers(lists: readonly Ranked[], weak: WeakCounts): "no_match" | "weak_rejected" | null {
  if (weak.weak > 0 && weak.weakKept === 0 && weak.other === 0) return "weak_rejected";
  if (lists.length > 0 && lists.every((l) => l.matchState === "no_match")) return "no_match";
  return null;
}

export interface Limits {
  /** The synthesis model's context; 0 = ask the server. */
  readonly contextTokens: number;
  /** Tokens kept free for the answer. */
  readonly answerTokens: number;
  /** The longest one retrieval from one node may take. */
  readonly retrieveTimeoutMs: number;
}

/** The answer, as the question's end reports it (relay v2's session.done, without the frame). */
export interface Answered {
  readonly answer: string;
  /** Document [n] in the answer is sources[n - 1]. */
  readonly sources: SourceRef[];
  readonly sourceLevels: Record<string, string>;
  readonly contextNote: string | null;
  /** Each node's best score among the documents the answer read: a number, for the router's measurement. */
  readonly nodeScores: Record<string, number>;
  readonly telemetry: relayProtocolV2.Telemetry;
}

export class QueryPipeline {
  readonly #llm: LLM;
  readonly #tokens: TokenCounter;
  readonly #limits: Limits;
  readonly #context: ContextOptions;

  constructor(llm: LLM, tokens: TokenCounter, limits: Limits, context: ContextOptions = CONTEXT_OFF) {
    this.#llm = llm;
    this.#tokens = tokens;
    this.#limits = limits;
    this.#context = context;
  }

  /** Refuse a prompt longer than MAX_PROMPT_TOKENS in the answer model's tokens. */
  /** Prompts over the limit go no further. Only a check: a slow tokenizer costs its accuracy, not the question. */
  async #withinLimit(question: string, runner: StageRunner): Promise<void> {
    const estimate = Math.ceil(length(question) / CHARS_PER_TOKEN_ESTIMATE);
    const counted = (s: AbortSignal) => this.#tokens.count([question], s).then(([tokens = estimate]) => tokens);
    const tokens = await runner.optional("limit", counted, LIMIT_TIMEOUT_MS, estimate);
    if (tokens > MAX_PROMPT_TOKENS) {
      log("pipeline_prompt_too_large", { tokens });
      throw new SessionFailure("too_large");
    }
  }

  async run(session: Session, started = Date.now()): Promise<Answered> {
    const runner = new StageRunner(started + session.deadlineMs, session.signal, session.sessionId, { ceilingAt: started + HARD_CEILING_MS });
    const done = await this.#run(session, runner);
    log("pipeline_done", {
      session_id: session.sessionId, outcome: done.telemetry.outcome, chunks: done.telemetry.chunks_returned,
      answered: done.telemetry.node_ids.length, withheld: session.withheld,
    });
    return done;
  }

  async #run(session: Session, runner: StageRunner): Promise<Answered> {
    const signal = session.signal;
    const question = session.prompt;
    await this.#withinLimit(question, runner);
    const mentions = fileMentions(question);
    const retrieveTimeout = this.#limits.retrieveTimeoutMs + RETRIEVE_MARGIN_MS;
    const rewriteIt = (s: AbortSignal) => analyse(this.#llm, question, s, session.turns);
    const short = length(question) <= MAX_QUERY_CHARS;
    // The first search runs while the rewrite is still thinking, so only a coverage cue can already say "broad".
    const firstTopK = topKFor(coverageCue(question) === null ? "search" : "broad");

    const lists: Ranked[] = [];
    let rewrite: Rewrite;
    if (short) {
      // Analysis and a search of the question as typed, at once: the search needs nothing from the analysis.
      const [analysed, first] = await Promise.all([
        runner.optional("rewrite", rewriteIt, REWRITE_TIMEOUT_MS, rewriteOf(question)),
        runner.run("retrieve", (s) => everywhere(session, search(question, { topK: firstTopK, mentions }), s), retrieveTimeout),
      ]);
      rewrite = analysed;
      lists.push(...first);
    } else {
      // Too long to search as typed: only the rewrite's condensed queries reach the nodes.
      rewrite = await runner.optional("rewrite", rewriteIt, REWRITE_TIMEOUT_MS, rewriteOf(question));
      if (rewrite.fallback) log("pipeline_long_prompt_searched_by_its_end", { session_id: session.sessionId });
    }
    // The path is decided from evidence (classify.ts): the model's label, file mentions that resolve, how the first
    // search's top hits spread over documents, scope wording. No retrieval of its own: the first search ran above,
    // beside the rewrite. A long prompt had no first search, so it has no dispersion (its hits are empty).
    const evidence: Evidence = {
      question: short ? question : tail(question), modelLabel: rewrite.modelLabel, mentions,
      hits: fuse(lists).map((c) => ({ source: c.source })), hasPreviousTurn: session.turns.length > 0,
    };
    const verdict = classify(evidence);
    const path: QuestionPath = verdict.path;
    rewrite = { ...rewrite, queryType: queryTypeOf(path, rewrite.modelLabel), forcedBroad: path === "broad" && rewrite.modelLabel !== "broad" };
    log("pipeline_analysed", {
      session_id: session.sessionId, verticals: rewrite.verticals.join(","), query_type: rewrite.queryType, count: rewrite.queries.length,
      forced_broad: rewrite.forcedBroad, path, path_confidence: Math.round(verdict.confidence * 100) / 100,
    });
    const broad = rewrite.queryType === "broad";

    let schemas: Chunk[] = [];
    // Spreadsheet questions: the model writes SQL from the nodes' schema cards, each node runs it (tabular.ts).
    const sql = new tabular.TabularRun();
    if (searched(rewrite).includes("tabular") && session.nodes.length > 0) {
      const started = Date.now();
      // A stage that times out keeps what `sql` recorded: a result already computed still reaches the answer.
      const computing = runner.optional("sql", (s) => tabular.compute(session, this.#llm, question, mainQuery(rewrite), mentions, s, sql, this.#limits.contextTokens), SQL_TIMEOUT_MS, sql);
      if (broad) {
        // A broad question runs SQL too, so the answer can use computed figures; the full schemas are its fallback
        // for a question SQL cannot take ("describe the data"), fetched alongside so the fallback costs no time.
        const described = runner.optional("schemas", (s) => tabular.describe(session, mainQuery(rewrite), mentions, s), retrieveTimeout, [] as Chunk[]);
        const [, found] = await Promise.all([computing, described]);
        if (sql.results.length === 0) schemas = found;
      } else await computing;
      if (!sql.finished) tabular.logRun(session, sql, Date.now() - started);
    }
    const computed = sql.results.map((r) => r.chunk);
    const sqlRan = computed.length > 0;
    // A broad question that SQL could not take falls back to the schemas without a "could not compute" notice.
    // Spreadsheets are always searched, so a text question can reach SQL and be declined on an unrelated table:
    // that is silent. The notice is for a question that asked for a computation (the rewrite chose spreadsheets, or the path is aggregate).
    const askedToCompute = rewrite.verticals.includes("tabular") || path === "aggregate";
    const couldNotCompute = broad || !askedToCompute ? null : sql.couldNotCompute;

    // What the rewritten queries found, kept apart from the first search's: a follow-up's first search used the unresolved wording.
    const rewritten: Ranked[] = [];
    if (narrows(rewrite, question)) {
      const kept = searched(rewrite).filter((v) => !(sqlRan && v === "tabular"));
      const verticals = kept.length > 0 ? kept : ALL_VERTICALS;
      const topK = topKFor(rewrite.queryType);
      const calls: (readonly [SessionNode, RetrieveRequest])[] = rewrite.queries.flatMap((query) => session.nodes.map((node) => [node, search(query, {
        topK, verticals, queryType: rewrite.queryType, intent: rewrite.intent, entities: rewrite.entities, mentions,
      })] as const));
      if (!short) {
        const found = await runner.run("retrieve", (s) => fanOut(session, calls, s), retrieveTimeout); // the only search this question gets
        lists.push(...found);
        rewritten.push(...found);
      } else {
        // The question as typed has been to every node, so these needn't wait for the slowest.
        const searched = (s: AbortSignal) => fanOut(session, calls, s, { settleMs: SETTLE_MS });
        const found = await runner.optional("retrieve_rewritten", searched, retrieveTimeout, [] as Ranked[]);
        lists.push(...found);
        rewritten.push(...found);
      }
    }

    // A broad question reads every document, not only the ones its words match (survey.ts).
    const broadStart = Date.now();
    // A document question reads just the document(s) it names or that its first search concentrated on.
    // A follow-up ("Summarize that document") is read from what the rewritten search found: its first search used the unresolved wording.
    const followUpHits = session.turns.length > 0 ? fuse(rewritten).map((c) => ({ source: c.source })) : [];
    const targetEvidence: Evidence = followUpHits.length === 0 ? evidence : {
      ...evidence, hits: followUpHits, mentions: [...new Set([...mentions, ...rewrite.queries.flatMap((q) => fileMentions(q))])],
    };
    const targets = path === "document" ? documentTargets(targetEvidence) : [];
    const surveyed = broad && session.nodes.length > 0
      ? (targets.length > 0 ? await this.#readNamed(session, runner, targets, lists) : await this.#survey(session, runner, rewrite, lists))
      : null;
    if (surveyed !== null) lists.push(...surveyed.lists);

    let findings: string[] = [];
    if (session.deep) {
      const found = await deep.hops(session, this.#llm, this.#tokens, runner, question, rewrite, signal, surveyed, lists);
      lists.push(...found.lists);
      findings = found.findings;
    }

    if (session.deep) session.thinking("Ranking results...");
    const on = this.#context.stages;
    const maxContext = await runner.run("budget", (s) => budget.contextLength(this.#llm, this.#limits.contextTokens, s), 15_000);
    const budgets = budgetsFor(rewrite.queryType, maxContext, { answerTokens: this.#limits.answerTokens, evidenceTokens: this.#context.evidenceTokens });
    const plan = await budget.plan(this.#tokens, {
      maxContext, reserve: budgets.answerTokens, system: ANSWER_SYSTEM, question, turns: session.turns,
    }, signal);
    const packedSchemas = await budget.pack(this.#tokens, schemas, Math.floor(plan.contextTokens / 4), signal);
    // Computed results are the answer's first documents, outside rerank and the cut, in a share of their own.
    const packedComputed = await budget.pack(this.#tokens, computed, Math.floor(plan.contextTokens / 4), signal);
    const schemaCost = (await this.#tokens.count([...packedSchemas, ...packedComputed].map(budget.rendered), signal)).reduce((a, b) => a + b, 0);
    // What the evidence share is a share of: the context less the answer's reserve, the system prompt and the question, before history.
    const available = (await budget.plan(this.#tokens, { maxContext, reserve: budgets.answerTokens, system: ANSWER_SYSTEM, question, turns: [] }, signal)).contextTokens;
    const left = plan.contextTokens - schemaCost;
    const room = on.has("budget") ? Math.min(left, evidenceFor(budgets, available)) : left;
    log("pipeline_budgets", {
      session_id: session.sessionId, query_type: rewrite.queryType, context_tokens: maxContext, answer_tokens: budgets.answerTokens,
      evidence_tokens: room, evidence_capped: on.has("budget"), top_k: budgets.topK, evidence_override: budgets.evidenceTokens !== null,
    });
    // A broad question's map reads each document whole before the answer sees it, so it is packed wide, then repacked into `room`.
    const surveyedDocs = (surveyed?.lists.length ?? 0) > 0;
    const skipRerank = broad && surveyedDocs;
    let { documents, weak } = await this.#evidence(runner, question, rewrite, lists, broad ? left : room, signal, skipRerank);

    // The answerability gate: too little of the question in the evidence, one wider search, then a refusal.
    if (on.has("gate") && !sqlRan && packedSchemas.length === 0 && coverage(question, documents) < GATE_MIN_COVERAGE) {
      const wider = await runner.optional("retrieve_wider",
        (s) => everywhere(session, search(question, { topK: WIDER_TOP_K, mentions }), s), retrieveTimeout, [] as Ranked[]);
      lists.push(...wider);
      ({ documents, weak } = await this.#evidence(runner, question, rewrite, lists, broad ? left : room, signal, skipRerank));
      if (coverage(question, documents) < GATE_MIN_COVERAGE) {
        log("context_gate_refused", { session_id: session.sessionId, documents: documents.length });
        const refusal = (couldNotCompute === null ? "" : tabular.couldNotComputeText(couldNotCompute)) + NOT_IN_SOURCES;
        session.token(refusal);
        return finished(refusal, [], [], rewrite, runner.stageMs, null);
      }
    }
    // Nothing here answers: every node said "no match", or the only candidates were weak and the reranker turned them all down.
    if (documents.length === 0 && !sqlRan && packedSchemas.length === 0 && couldNotCompute === null) {
      const reason = nothingAnswers(lists, weak);
      if (reason !== null) {
        log("pipeline_nothing_answers", { session_id: session.sessionId, reason });
        session.token(NOT_IN_SOURCES);
        return finished(NOT_IN_SOURCES, [], [], rewrite, runner.stageMs, null);
      }
    }
    // Map-reduce is on for every broad question, whatever CONTEXT_STAGES says (so the stage name is moot).
    if (broad && new Set(documents.map(documentKey)).size >= MAP_MIN_DOCUMENTS) {
      const wide = documents;
      session.thinking("Condensing what each document says...");
      // The map runs inside the broad path's one budget (BROAD_BUDGET_MS from the survey's start), and never into the answer's reserve.
      const reserve = Math.max(ANSWER_RESERVE_MIN_MS, ANSWER_RESERVE_SHARE * session.deadlineMs);
      const budgetLeft = broadStart + BROAD_BUDGET_MS - Date.now();
      const stageRoom = surveyedDocs
        ? runner.remaining() - reserve
        : Math.min(MAP_TIMEOUT_MS, runner.remaining() * (1 - BROAD_STAGE_SHARE));
      const timeout = Math.max(MAP_MIN_MS, Math.min(budgetLeft, stageRoom));
      // The notes land in `groups`/`notes` as they finish, so a stage that times out keeps them.
      const groups = groupByDocument(wide);
      const notes: (Chunk | null | undefined)[] = new Array<Chunk | null | undefined>(groups.length).fill(undefined);
      await runner.optional("map", (s) => this.#mapped(question, groups, notes, surveyedDocs, s, Date.now() + timeout), timeout, undefined);
      documents = this.#fromNotes(groups, notes, surveyedDocs, wide);
    }
    if (broad) documents = await budget.pack(this.#tokens, documents, room, signal);

    // Nothing computed, for a question only the spreadsheets could answer: say so, and nothing else.
    if (couldNotCompute !== null && rewrite.verticals.every((v) => v === "tabular")) {
      const text = tabular.couldNotComputeText(couldNotCompute).trimEnd();
      session.token(text);
      return finished(text, [], [], rewrite, runner.stageMs, null);
    }
    documents = [...packedComputed, ...documents];
    // A broad question SQL could not take falls back to the schemas: no note that a computation failed.
    const notes = !sqlRan && (broad || !askedToCompute) ? [] : tabular.answerNotes(sql, packedComputed.map((_, i) => i + 1));
    // Fixed text, whatever the model writes: an opening when nothing was computed, the warnings at the end.
    const opening = couldNotCompute === null ? "" : tabular.couldNotComputeText(couldNotCompute);
    const closing = packedComputed.length > 0 ? tabular.warningsText(sql.warnings) : "";
    if (opening !== "") session.token(opening);

    if (session.deep || broad) session.thinking("Writing the answer...");
    const prompt = answer.render(question, documents, packedSchemas, plan.history, notes);
    let text: string;
    if (session.deep && on.has("citecheck")) {
      // Checked before the person sees it: the whole answer, then its citations, then the text.
      const raw = await runner.run("synthesis", (s) => this.#llm.complete("synthesis", prompt, { maxTokens: budgets.answerTokens, signal: s }),
        runner.remaining());
      const checked = checkCitations(raw, documents);
      if (checked.removed > 0) log("context_citations_removed", { session_id: session.sessionId, count: checked.removed });
      text = checked.text;
      for (let i = 0; i < text.length; i += PIECE_CHARS) session.token(text.slice(i, i + PIECE_CHARS));
    } else {
      const sent: string[] = [];
      try {
        // The question's deadline holds until the first token; after it only silence (IDLE_GRACE_MS) ends the answer.
        text = await runner.stream("synthesis", (s, touch) => answer.stream(this.#llm, session, prompt, budgets.answerTokens, s, sent, touch));
      } catch (err) {
        // The person has been reading this answer: a deadline or a stalled model ends it, not the question.
        const notice = sent.length === 0 ? null : cutNotice(err);
        if (notice === null) throw err;
        log("answer_cut_short", { session_id: session.sessionId, chars: sent.join("").length, reason: err instanceof LLMStalled ? "stalled" : "deadline" });
        session.token(notice);
        text = sent.join("") + notice;
      }
    }

    if (closing !== "") session.token(closing);
    text = opening + text + closing;

    if (session.withheld) log("pipeline_withheld", { session_id: session.sessionId, count: session.withheld });
    // The levels the answer drew on: its documents and schemas, and every chunk a deep
    // finding quotes (the findings are stored with it).
    const drewOn = [...documents, ...packedSchemas, ...(session.deep ? lists.flatMap((r) => r.chunks) : [])];
    const note = findings.length > 0 ? cut(`[Deep search context — what each search found:\n${findings.join("\n\n")}]`, MAX_TURN_CHARS) : null;
    return finished(text, documents, drewOn, rewrite, runner.stageMs, note);
  }

  /** The documents the answer reads: fused, then through the engine's stages that are on, packed into `room`. */
  async #evidence(
    runner: StageRunner, question: string, rewrite: Rewrite, lists: readonly Ranked[], room: number, signal: AbortSignal,
    skipRerank = false,
  ): Promise<{ documents: Chunk[]; weak: WeakCounts }> {
    const on = this.#context.stages;
    const broad = rewrite.queryType === "broad";
    const before = fuse(lists, broad ? BROAD_PER_NODE_CAP : PER_NODE_CAP);
    const pool = on.has("dedupe") ? dedupe(before) : before;
    let reranked = false as boolean; // set inside the rerank stage's callback
    // A survey's documents are condensed one by one from all their chunks: ordering the chunks by a
    // cross-encoder (7 to 11 s on a small GPU) changes nothing the answer reads. cover, spread and mmr use ranks, not scores.
    const scored = skipRerank ? pool : await runner.optional("rerank", async (s) => {
      const out = await rerank(this.#llm, question, pool, s);
      reranked = willRerank(this.#llm, pool);
      return out;
    }, RERANK_TIMEOUT_MS, pool);
    // Candidates a node flagged weak stay only if the reranker (the first `judged` chunks of its output carry
    // its score) rates them; every later stage, cover included, sees the filtered list. A survey's chunks are
    // read by name: nothing is dropped.
    let counts: WeakCounts = { weak: 0, weakKept: 0, other: 0 };
    let ranked = scored;
    if (!skipRerank) {
      const judged = reranked ? Math.min(pool.length, CANDIDATES) : 0;
      ({ ranked, counts } = judgeWeak(scored, judged, reranked, this.#context.weakMinScore, this.#context.weakUnjudged));
      if (counts.weak > 0) log("context_weak", { ...counts, reranked });
    }
    // The relative cut keeps chunks scoring at least tau x the best. A coverage question's best
    // chunk is whatever matches its generic words (exam logistics), and every lecture chunk
    // scores far below it, so for a broad question the cut would silently re-cap the evidence
    // to a handful of chunks: it is skipped (the survey's own per-document reading bounds the pool).
    let chosen = on.has("cut") && !broad ? cutBelow(ranked, this.#context.cutTau, reranked) : ranked;
    let pinned = 0;
    if (on.has("cover")) ({ chunks: chosen, pinned } = cover(chosen, ranked, lists));
    // A broad question: one chunk of every document first, then mmr (on for it whatever CONTEXT_STAGES
    // says) spreads the rest over the documents and wording; mmr only reorders, it drops nothing.
    if (broad) ({ chunks: chosen, pinned } = spread(chosen));
    if (on.has("mmr") || broad) chosen = mmr(chosen, pinned);
    if (on.has("compress")) chosen = compress(chosen, terms([question, ...rewrite.queries].join(" ")));
    let documents = await budget.pack(this.#tokens, chosen, room, signal);
    if (on.has("order")) documents = edges(documents);
    if (on.size > 0) {
      log("context_engine", {
        stages: [...on].join(","), fused: before.length, deduped: pool.length, kept: chosen.length, packed: documents.length, reranked,
        query_type: rewrite.queryType, documents: new Set(documents.map(documentKey)).size, room,
      });
    }
    return { documents, weak: counts };
  }

  /**
   * Survey: list the documents, then read each one pinned by name. Fail-open at every step:
   * without a list or a read the question goes on as it did before.
   */
  async #survey(session: Session, runner: StageRunner, rewrite: Rewrite, lists: readonly Ranked[]): Promise<{
    docs: SourceDoc[]; attempted: Set<string>; lists: Ranked[];
  }> {
    const query = mainQuery(rewrite);
    const share = (ms: number) => Math.max(2_000, Math.min(ms, runner.remaining() * BROAD_STAGE_SHARE));
    session.thinking("Listing your documents...");
    const docs = await runner.optional("survey_list", (s) => listDocuments(session, query, s, SURVEY_MAX_SOURCES),
      share(SURVEY_SOURCES_TIMEOUT_MS), [] as SourceDoc[]);
    const read = docs.slice(0, SURVEY_READ_MAX_DOCUMENTS);
    const got: Ranked[] = [];
    if (read.length > 0) {
      await runner.optional("survey", (s) => readDocuments(session, read, SURVEY_READ_QUERY, s, {
        into: got,
        onStart: (doc, n, of) => { session.thinking(`Reading ${shortName(doc.name)} (${String(n)} of ${String(of)})...`); },
      }), share(SURVEY_TIMEOUT_MS), undefined);
    }
    const out = [...got]; // a stage that timed out may still be adding
    const kept = new Set(out.flatMap((r) => r.chunks.map((c) => `${c.nodeId}\0${c.source}`)));
    log("pipeline_survey", {
      session_id: session.sessionId, listed: docs.length, read: read.length, with_chunks: kept.size,
      chunks: out.reduce((n, r) => n + r.chunks.length, 0), already_found: new Set(lists.flatMap((r) => r.chunks.map(documentKey))).size,
    });
    return { docs, attempted: new Set(read.map((d) => d.name)), lists: out };
  }

  /**
   * The document path: read only `names` (whole-document reads through readDocuments, as the survey does), each from
   * the nodes whose first search named it, with the broad budget's per-document depth.
   */
  async #readNamed(session: Session, runner: StageRunner, names: readonly string[], lists: readonly Ranked[]): Promise<{
    docs: SourceDoc[]; attempted: Set<string>; lists: Ranked[];
  }> {
    const docs: SourceDoc[] = names.map((name) => ({
      name, nodes: lists.filter((r) => r.chunks.some((c) => c.source === name)).map((r) => r.node).filter((n, i, all) => all.indexOf(n) === i),
    })).filter((d) => d.nodes.length > 0);
    const got: Ranked[] = [];
    const share = Math.max(2_000, Math.min(SURVEY_TIMEOUT_MS, runner.remaining() * BROAD_STAGE_SHARE));
    await runner.optional("survey", (s) => readDocuments(session, docs, SURVEY_READ_QUERY, s, {
      into: got, topK: BROAD.topK,
      onStart: (doc, n, of) => { session.thinking(`Reading ${shortName(doc.name)} (${String(n)} of ${String(of)})...`); },
    }), share, undefined);
    log("pipeline_document", { session_id: session.sessionId, named: names.length, read: docs.length, chunks: got.reduce((n, r) => n + r.chunks.length, 0) });
    return { docs, attempted: new Set(docs.map((d) => d.name)), lists: [...got] };
  }

  /**
   * Map-reduce's map: each document (all its chunks, in order) reduced to what bears on the
   * question. The reduction keeps the document's first chunk's identity, so a citation points at
   * a real chunk of that document. A document with nothing is dropped, unless `keepExcerpts`
   * (the survey read it by name, so it is in the folder and the question is about everything):
   * then it stays as an excerpt of its best chunk.
   */
  async #mapped(
    question: string, read: readonly (readonly Chunk[])[], out: (Chunk | null | undefined)[], keepExcerpts: boolean, signal: AbortSignal, until: number,
  ): Promise<void> {
    let next = 0;
    let finished = 0;
    let spent = 0;
    let stopped = 0;
    const aborted = () => signal.aborted; // read afresh after every await
    const worker = async () => {
      while (next < read.length && !aborted()) {
        // A call that cannot finish in the time left would only hold the server: the rest stay excerpts.
        if (finished > 0 && until - Date.now() < spent / finished) {
          stopped = read.length - next;
          return;
        }
        const i = next++;
        const chunks = read[i] as Chunk[];
        const first = chunks[0] as Chunk;
        const text = cut(chunks.map((c) => c.text).join("\n\n"), MAP_INPUT_CHARS);
        // A survey (every document of a folder, for a question about all of it) takes notes on what each
        // document teaches. It must not ask what "helps answer the question": the small model said NONE
        // to that for every lecture of a real folder.
        const prompt = keepExcerpts ? surveyNotes(first.source, text) : mapDocument(question, first.source, text);
        const began = Date.now();
        let reply: string;
        try {
          // The call may wait in the server's queue behind the others: it gets the stage's remaining time, not a flat 60 s.
          reply = (await this.#llm.complete("synthesis", prompt, {
            maxTokens: keepExcerpts ? SURVEY_NOTES_TOKENS : MAP_ANSWER_TOKENS, signal, timeoutMs: Math.max(1_000, until - began),
          })).trim();
        } catch (err) {
          if (aborted()) return;
          log("context_map_call_failed", { error_type: err instanceof Error ? err.name : typeof err });
          continue; // this document stays unread: an excerpt stands in for it
        }
        if (aborted()) return;
        spent += Date.now() - began;
        finished++;
        if (reply === "" || reply.toUpperCase().startsWith(NOTHING)) {
          // Nothing came back: the document's own text stands in for its notes, so it is still covered.
          out[i] = keepExcerpts ? excerpt(chunks) : null;
        } else out[i] = { ...first, text: cut(reply, chunks.length > 1 ? MAP_REPLY_CHARS : first.text.length) };
      }
    };
    await Promise.all(Array.from({ length: Math.min(MAP_CONCURRENCY, read.length) }, worker));
    if (stopped > 0) log("context_map_stopped_early", { documents: read.length, not_started: stopped });
  }

  /**
   * The documents after the map, whether it finished or not: a note where one was made; for a
   * document it never reached, its own text cut short (so every lecture is still represented);
   * a document the model found nothing in is dropped unless the survey read it by name. Only when
   * a non-survey map kept nothing at all does the answer read `wide`, as before.
   */
  #fromNotes(
    groups: readonly (readonly Chunk[])[], notes: readonly (Chunk | null | undefined)[], keepExcerpts: boolean, wide: readonly Chunk[],
  ): Chunk[] {
    const kept = groups.flatMap((g, i) => {
      const note = notes[i];
      return note === undefined ? [excerpt(g)] : note === null ? [] : [note];
    });
    const made = notes.filter((n) => n !== undefined && n !== null).length;
    log("context_mapped", { documents: groups.length, notes: made, excerpts: kept.length - made, kept: kept.length });
    return kept.length > 0 || keepExcerpts ? kept : [...wide];
  }
}

/** A document's chunks, in order, as one chunk with the first one's identity, cut to MAP_EXCERPT_CHARS. */
function excerpt(chunks: readonly Chunk[]): Chunk {
  return { ...(chunks[0] as Chunk), text: cut(chunks.map((c) => c.text).join("\n\n"), MAP_EXCERPT_CHARS) };
}

/** The documents the map reads (at most MAP_MAX_DOCUMENTS), each with all its chunks in order. */
function groupByDocument(documents: readonly Chunk[]): Chunk[][] {
  const groups = new Map<string, Chunk[]>();
  for (const d of documents) groups.set(documentKey(d), [...(groups.get(documentKey(d)) ?? []), d]);
  return Array.from(groups.values()).slice(0, MAP_MAX_DOCUMENTS);
}

/** The notice for an answer cut off by `err`, or null when `err` is not a cut (a cancellation, a bad server). */
function cutNotice(err: unknown): string | null {
  if (err instanceof LLMStalled) return CUT_NOTICE_STALLED;
  return err instanceof SessionFailure && err.code === "deadline_exceeded" ? CUT_NOTICE_DEADLINE : null;
}

/** A document of a node: what the map groups chunks by. */
function documentKey(c: Chunk): string {
  return `${c.nodeId}\0${c.source}`;
}

function finished(
  text: string, documents: readonly Chunk[], drewOn: readonly Chunk[], rewrite: Rewrite, stageMs: Record<string, number>, note: string | null,
): Answered {
  const nodeScores: Record<string, number> = {};
  for (const { nodeId, score } of documents) nodeScores[nodeId] = Math.max(nodeScores[nodeId] ?? Number.NEGATIVE_INFINITY, score);
  const levels: Record<string, string> = {};
  for (const chunk of drewOn) {
    const current = levels[chunk.nodeId];
    if (current === undefined || clearanceScore(parseClearance(chunk.level)) > clearanceScore(parseClearance(current))) {
      levels[chunk.nodeId] = chunk.level;
    }
  }
  return {
    answer: cut(text, MAX_ANSWER_CHARS),
    sources: documents.slice(0, MAX_SOURCES_PER_ANSWER).map(refOf),
    sourceLevels: levels,
    contextNote: note,
    nodeScores,
    telemetry: {
      outcome: documents.length > 0 || drewOn.length > 0 ? "ok" : "no_results",
      intent: cut(rewrite.intent, 200) || null,
      verticals: [...rewrite.verticals],
      node_ids: Object.keys(levels).sort(),
      chunks_returned: documents.length,
      stage_ms: stageMs,
      prompt_version: ANSWER_VERSION,
    },
  };
}
