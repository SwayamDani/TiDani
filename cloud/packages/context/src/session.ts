// One question, as the pipeline sees it (orchestrator/src/relay/sessions.py SessionContext,
// core/models.py Chunk).
//
// Everything about access was decided before the pipeline runs: it searches exactly
// `nodes`, sees exactly `turns`, and reaches a node only through `retrieve`, which QueryDO
// implements over the node's grant. The **content ceiling** (RFC 0001 §6.3) is applied
// here, in the one place every retrieval passes: when a content stage's LLM endpoint is
// external, no chunk and no earlier turn above the ceiling reaches the pipeline at all, and
// what was withheld is counted.

import { type Clearance, clearanceScore, displaySource, parseClearance, type relayProtocolV2, resultMatch } from "@swarm/contracts";
import { type ErrorCode, SessionFailure } from "./errors.ts";
import { MAX_EVENT_CHARS, MAX_SNIPPET_CHARS } from "./limits.ts";
import { cut } from "./text.ts";

export type RetrieveRequest = relayProtocolV2.RetrieveRequest;
export type RetrievedChunk = relayProtocolV2.RetrievedChunk;
export type SourceRef = relayProtocolV2.SourceRef;
export type Turn = relayProtocolV2.Turn;
export type Vertical = RetrievedChunk["vertical"];
export type QueryType = RetrieveRequest["query_type"];

/** A node the question may search: its id routes and cites, its name is what the model sees. */
export interface SessionNode {
  readonly nodeId: string;
  readonly name: string;
}

/** One node's answer to one retrieval: QueryDO's checked copy of the node's frame. */
export interface RetrieveAnswer {
  readonly ok: boolean;
  readonly errorCode: ErrorCode | null;
  readonly results: readonly RetrievedChunk[];
  readonly sourceNames: readonly string[];
  /**
   * The node's verdict on the whole answer: "match", "weak" (candidates the cloud's reranker
   * judges) or "no_match" (an ok answer with nothing on the question's topic). null = unknown,
   * an older node: behave as before.
   */
  readonly matchState: "match" | "weak" | "no_match" | null;
}

/** How the pipeline reaches the world: QueryDO's, or a test's. */
export interface Transport {
  retrieve(node: SessionNode, request: RetrieveRequest, signal: AbortSignal): Promise<RetrieveAnswer>;
  /** A thinking step or a token for the person; false when it can't be taken (too many frames). */
  emit(kind: "thinking" | "token", content: string): boolean;
}

export interface SessionInit {
  readonly sessionId: string;
  readonly orgId: string;
  readonly prompt: string;
  readonly mode: "normal" | "deep";
  readonly turns: readonly Turn[];
  readonly nodes: readonly SessionNode[];
  readonly deadlineMs: number;
  /** The highest level content may have to reach a model; null = no limit. */
  readonly ceiling: string | null;
  /** Aborted when the question is cancelled; never caught by a stage. */
  readonly signal: AbortSignal;
}

function within(level: string, ceiling: number | null): boolean {
  return ceiling === null || clearanceScore(parseClearance(level)) <= ceiling;
}

export class Session {
  readonly sessionId: string;
  readonly orgId: string;
  readonly prompt: string;
  readonly mode: "normal" | "deep";
  readonly turns: readonly Turn[];
  readonly nodes: readonly SessionNode[];
  readonly deadlineMs: number;
  readonly signal: AbortSignal;
  /** Chunks, names and turns kept from the model by the ceiling. */
  withheld: number;
  readonly #ceiling: number | null;
  readonly #transport: Transport;

  constructor(init: SessionInit, transport: Transport) {
    this.#ceiling = init.ceiling === null ? null : clearanceScore(parseClearance(init.ceiling));
    const turns = init.turns.filter((t) => within(t.level, this.#ceiling));
    this.sessionId = init.sessionId;
    this.orgId = init.orgId;
    this.prompt = init.prompt;
    this.mode = init.mode;
    this.turns = turns;
    this.nodes = init.nodes;
    this.deadlineMs = init.deadlineMs;
    this.signal = init.signal;
    this.withheld = init.turns.length - turns.length;
    this.#transport = transport;
  }

  get deep(): boolean {
    return this.mode === "deep";
  }

  #event(kind: "thinking" | "token", content: string): void {
    if (!this.#transport.emit(kind, cut(content, MAX_EVENT_CHARS))) throw new SessionFailure("backpressure");
  }

  thinking(text: string): void {
    this.#event("thinking", text);
  }

  token(text: string): void {
    this.#event("token", text);
  }

  async retrieve(node: SessionNode, request: RetrieveRequest, signal: AbortSignal): Promise<RetrieveAnswer> {
    const received = await this.#transport.retrieve(node, request, signal);
    // Nothing absolute reaches a prompt, a citation or a log: an older node sends absolute paths.
    let answer: RetrieveAnswer = {
      ...received,
      results: received.results.map((c) => ({ ...c, source: displaySource(c.source, typeof c.metadata["path"] === "string" ? c.metadata["path"] : null) })),
      sourceNames: received.sourceNames.map((name) => displaySource(name)),
    };
    if (this.#ceiling !== null && answer.sourceNames.length > 0) {
      // A document name carries no level, so it cannot be shown to be within the ceiling.
      this.withheld += answer.sourceNames.length;
      answer = { ...answer, sourceNames: [] };
    }
    if (this.#ceiling === null || answer.results.length === 0) return answer;
    const kept = answer.results.filter((c) => within(c.level, this.#ceiling));
    if (kept.length === answer.results.length) return answer;
    this.withheld += answer.results.length - kept.length;
    return { ...answer, results: kept };
  }
}

/**
 * One retrieved chunk, labelled with the node it came from. `level` is what the node labelled
 * it with, already checked by QueryDO against the grant's.
 */
export interface Chunk {
  readonly text: string;
  readonly score: number;
  readonly source: string;
  readonly nodeId: string;
  readonly nodeName: string;
  readonly chunkId: string;
  readonly level: Clearance;
  readonly vertical: Vertical;
  readonly metadata: Readonly<Record<string, unknown>>;
  /** The node's verdict: "weak" = a candidate the reranker judges; null = unknown (an older node). */
  readonly match: "match" | "weak" | null;
}

/** `state` is the node's verdict on the whole answer; weak wins over match, whichever level says it. */
export function chunkOf(c: RetrievedChunk, node: SessionNode, state: RetrieveAnswer["matchState"] = null): Chunk {
  const own = resultMatch(c.metadata);
  const match = own === "weak" || state === "weak" ? "weak" : own === "match" || state === "match" ? "match" : null;
  return {
    text: c.text, score: c.score, source: c.source, nodeId: node.nodeId, nodeName: node.name, chunkId: c.chunk_id,
    level: c.level, vertical: c.vertical, metadata: { ...c.metadata }, match,
  };
}

/**
 * A tabular chunk's kind: `metadata.kind` (swarm_contracts.tabular, the Rust node), or
 * `metadata.type` as the Python node wrote it.
 */
export function tabularKind(c: { readonly metadata: Readonly<Record<string, unknown>> }): string | null {
  const kind = c.metadata["kind"] ?? c.metadata["type"];
  return typeof kind === "string" ? kind : null;
}

/** A node's report that the SQL it was sent failed, not content. */
export function isSqlError(c: Chunk): boolean {
  return tabularKind(c) === "sql_error";
}

/** A `schema`-mode chunk: every card of a node's tables in one text. */
export function isSchema(c: Chunk): boolean {
  return tabularKind(c) === "schema";
}

/** The citation for this chunk. Its snippet goes to the live answer only; nothing stores it. */
export function refOf(c: Chunk): SourceRef {
  return {
    node_id: c.nodeId, source: c.source, chunk_id: c.chunkId, level: c.level, score: c.score,
    snippet: cut(c.text, MAX_SNIPPET_CHARS) || null,
  };
}
