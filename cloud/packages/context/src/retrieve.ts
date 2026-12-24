// Fan a request out to nodes and fuse what comes back (orchestrator/src/pipeline/retrieve.py).
//
// Every node ranks its own results, but node scores are not comparable: one node may score
// 0..1 and another report raw logits, and a node could inflate its own. So results are fused
// by **rank** (reciprocal rank fusion): each ranked list, one per node per request,
// contributes 1 / (k + rank) to each chunk. The scores nodes report are ignored. Duplicates
// (the same chunk from two passes) fuse into one, and no node may fill more than
// `perNodeCap` places.

import { Cancelled } from "./errors.ts";
import { MAX_ENTITIES, MAX_ENTITY_CHARS, MAX_QUERY_CHARS, MAX_SOURCE_MENTIONS, MAX_TOP_K } from "./limits.ts";
import { log } from "./log.ts";
import { ALL_VERTICALS } from "./rewrite.ts";
import { type Chunk, chunkOf, isSqlError, type QueryType, type RetrieveAnswer, type RetrieveRequest, type Session, type SessionNode, type Vertical } from "./session.ts";
import { cut } from "./text.ts";

export const RRF_K = 60;
export const PER_NODE_CAP = 20;
/** How long a fan-out with settling waits for the rest, once half the nodes have answered each query. */
export const SETTLE_MS = 5_000;

/** One node's answer to one request, best first. */
export interface Ranked {
  readonly node: SessionNode;
  readonly chunks: readonly Chunk[];
  /** The request's query: which sub-question this list answers (the context engine's cover). */
  readonly query?: string;
  /** The node's verdict on this answer; null = unknown (an older node). */
  readonly matchState: RetrieveAnswer["matchState"];
}

export interface SearchOptions {
  readonly topK?: number;
  readonly verticals?: readonly Vertical[];
  readonly queryType?: QueryType;
  readonly intent?: string | null;
  readonly entities?: Readonly<Record<string, string>>;
  readonly mentions?: readonly string[];
}

/** A `search` retrieval, every field within the node protocol's limits. */
export function search(query: string, o: SearchOptions = {}): RetrieveRequest {
  const verticals = (o.verticals ?? ALL_VERTICALS).filter((v) => ALL_VERTICALS.includes(v));
  const entities: Record<string, string> = {};
  for (const [k, v] of Object.entries(o.entities ?? {}).slice(0, MAX_ENTITIES)) entities[cut(k, 100)] = cut(v, MAX_ENTITY_CHARS);
  return {
    mode: "search", query: cut(query, MAX_QUERY_CHARS), top_k: Math.max(1, Math.min(o.topK ?? 10, MAX_TOP_K)),
    query_type: o.queryType ?? "search", verticals: verticals.length > 0 ? verticals : [...ALL_VERTICALS],
    intent: o.intent ? cut(o.intent, 200) : null, entities, source_mentions: (o.mentions ?? []).slice(0, MAX_SOURCE_MENTIONS),
    schema_opts: null, sql: null,
  };
}

/**
 * Every call at once; a node that fails or refuses contributes nothing, and never fails the
 * others. With `settleMs`, that long after half the nodes have answered each query, a node
 * still to answer contributes nothing either.
 */
export async function fanOut(
  session: Session, calls: readonly (readonly [SessionNode, RetrieveRequest])[], signal: AbortSignal, o: { readonly settleMs?: number } = {},
): Promise<Ranked[]> {
  const start = Date.now();
  const results: (PromiseSettledResult<RetrieveAnswer> | undefined)[] = calls.map(() => undefined);
  const asked = new Map<string, number>();
  for (const [, request] of calls) asked.set(request.query, (asked.get(request.query) ?? 0) + 1);
  const got = new Map<string, number>();
  let slowest = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let settle = (): void => undefined;
  const settling = new Promise<void>((resolve) => { settle = resolve; });
  const answered = (query: string) => {
    got.set(query, (got.get(query) ?? 0) + 1);
    if (o.settleMs === undefined || timer !== undefined) return;
    if ([...asked].every(([q, n]) => (got.get(q) ?? 0) * 2 >= n)) timer = setTimeout(settle, o.settleMs);
  };
  const pending = calls.map(async ([node, request], i) => {
    try {
      const value = await session.retrieve(node, request, signal);
      results[i] = { status: "fulfilled", value };
      if (value.ok) answered(request.query);
    } catch (reason) {
      results[i] = { status: "rejected", reason };
    }
    slowest = Date.now() - start;
  });
  await Promise.race([Promise.all(pending), settling]);
  clearTimeout(timer);
  const ranked: Ranked[] = [];
  results.forEach((result, i) => {
    const [node] = calls[i] ?? [];
    if (node === undefined || result === undefined) return;
    if (result.status === "rejected") {
      if (result.reason instanceof Cancelled) throw result.reason; // cancellation is not a node's failure
      log("retrieve_node_failed", { node_id: node.nodeId, error_type: result.reason instanceof Error ? result.reason.name : typeof result.reason });
      return;
    }
    if (!result.value.ok) {
      log("retrieve_node_refused", { node_id: node.nodeId, code: result.value.errorCode ?? "none" });
      return;
    }
    // A no_match answer is a normal ok answer with an empty list.
    const state = result.value.matchState;
    ranked.push({ node, chunks: result.value.results.map((c) => chunkOf(c, node, state)), query: calls[i]?.[1].query ?? "", matchState: state });
  });
  log("retrieve_fan_out_done", {
    session_id: session.sessionId, count: calls.length, answered: ranked.length, ms: Date.now() - start, slowest_ms: slowest,
    left: results.filter((r) => r === undefined).length,
    no_match: ranked.filter((r) => r.matchState === "no_match").length, weak: ranked.filter((r) => r.matchState === "weak").length,
  });
  return ranked;
}

export function everywhere(session: Session, request: RetrieveRequest, signal: AbortSignal): Promise<Ranked[]> {
  return fanOut(session, session.nodes.map((node) => [node, request] as const), signal);
}

/** Reciprocal rank fusion across every list; duplicates merged, each node capped. */
export function fuse(lists: readonly Ranked[], perNodeCap = PER_NODE_CAP): Chunk[] {
  const scores = new Map<string, number>();
  const first = new Map<string, Chunk>();
  for (const ranked of lists) {
    let rank = 0;
    for (const chunk of ranked.chunks) {
      if (isSqlError(chunk)) continue;
      const key = `${chunk.nodeId}\0${chunk.chunkId}`;
      scores.set(key, (scores.get(key) ?? 0) + 1 / (RRF_K + rank + 1));
      if (!first.has(key)) first.set(key, chunk);
      rank++;
    }
  }
  const order = Array.from(first.keys()).sort((a, b) => (scores.get(b) ?? 0) - (scores.get(a) ?? 0));
  const taken = new Map<string, number>();
  const fused: Chunk[] = [];
  for (const key of order) {
    const chunk = first.get(key);
    if (chunk === undefined) continue;
    const n = taken.get(chunk.nodeId) ?? 0;
    if (n >= perNodeCap) continue;
    taken.set(chunk.nodeId, n + 1);
    fused.push({ ...chunk, score: scores.get(key) ?? 0 });
  }
  return fused;
}
