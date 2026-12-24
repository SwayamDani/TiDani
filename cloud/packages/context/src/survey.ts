// Survey: for a broad question, read every document, not only the ones the question's words
// happen to match (the "cheat sheet for everything in class" failure: the words matched four
// exam-logistics chunks, and the lectures never reached the answer).
//
//     list      the nodes' ranked `sources` mode: at most SURVEY_MAX_SOURCES names, with the
//               nodes that listed each (a document lives on the nodes that named it)
//     read      one search per document, pinned to it by `source_mentions`, a few
//               representative chunks each, with bounded concurrency
//
// Both go through Session.retrieve like every search, so grants and the content ceiling apply
// unchanged (under an external ceiling a document name can't be shown, the list is empty, and
// the pipeline carries on as it did before the survey existed). Nothing here is required: the
// caller runs each part under StageRunner.optional, and a partial read is kept.

import { Cancelled } from "./errors.ts";
import { MAX_QUERY_CHARS, MAX_SOURCE_NAME_CHARS } from "./limits.ts";
import { fanOut, type Ranked, search } from "./retrieve.ts";
import type { RetrieveRequest, Session, SessionNode } from "./session.ts";
import { cut, length } from "./text.ts";

/** Names listed for a broad question (deep mode's hops use the list too); only the first SURVEY_READ_MAX_DOCUMENTS are read. */
export const SURVEY_MAX_SOURCES = 40;
/** Documents the survey reads, best-ranked first, and the map condenses: see MAP_MAX_DOCUMENTS in pipeline.ts. */
export const SURVEY_READ_MAX_DOCUMENTS = 10;
/** Representative chunks asked of a node for one document. */
export const SURVEY_TOP_K = 8;
/**
 * What each document is searched for: what it teaches, not the question's own words. A question
 * like "a cheat sheet for my midterm, every topic" matches each lecture's agenda and exam-logistics
 * slides, and the notes then come back about logistics.
 */
export const SURVEY_READ_QUERY = "main topics, key concepts, definitions, techniques and examples";
/** Documents read at once. */
export const SURVEY_CONCURRENCY = 6;

export interface SourceDoc {
  readonly name: string;
  readonly nodes: readonly SessionNode[];
}

/**
 * Generic probes searched besides the question. The listing is ranked by what a search finds, and
 * one query's top results cover only some of a folder (12 of 13 files for the question that
 * prompted this). A few plain probes reach the documents the question's own words don't.
 */
export const SURVEY_PROBES = ["introduction and overview", "lecture slides and notes", "summary and conclusions", "examples and exercises"];

/** The documents the nodes rank highest for `query` and the probes, best first, each with the nodes that named it. */
export async function listDocuments(session: Session, query: string, signal: AbortSignal, max: number): Promise<SourceDoc[]> {
  const requests = [query, ...SURVEY_PROBES].map((q): RetrieveRequest => ({
    mode: "sources", query: cut(q, MAX_QUERY_CHARS), top_k: max, query_type: "search",
    verticals: ["text", "code", "tabular"], intent: null, entities: {}, source_mentions: [], schema_opts: null, sql: null,
  }));
  const calls = requests.flatMap((request) => session.nodes.map((node) => [node, request] as const));
  const results = await Promise.allSettled(calls.map(([node, request]) => session.retrieve(node, request, signal)));
  const docs = new Map<string, SessionNode[]>();
  results.forEach((result, i) => {
    const node = calls[i]?.[0];
    if (result.status === "rejected") {
      if (result.reason instanceof Cancelled) throw result.reason;
      return;
    }
    if (!result.value.ok || node === undefined) return;
    for (const name of result.value.sourceNames) {
      const nodes = docs.get(name) ?? [];
      if (!nodes.includes(node)) docs.set(name, [...nodes, node]);
    }
  });
  return Array.from(docs, ([name, nodes]) => ({ name, nodes })).slice(0, max);
}

/**
 * Search `query` inside each document in turn, `concurrency` at a time, adding every answer to
 * `into` as it arrives (so a stage that times out leaves what it read). `onStart` is told
 * which document (1-based) and how many.
 */
export async function readDocuments(
  session: Session, docs: readonly SourceDoc[], query: string, signal: AbortSignal,
  o: { into: Ranked[]; topK?: number; concurrency?: number; onStart?: (doc: SourceDoc, n: number, of: number) => void },
): Promise<void> {
  let next = 0;
  const worker = async () => {
    while (next < docs.length && !signal.aborted) {
      const i = next++;
      const doc = docs[i] as SourceDoc;
      if (length(doc.name) > MAX_SOURCE_NAME_CHARS) continue;
      o.onStart?.(doc, i + 1, docs.length);
      const request = search(query, { topK: o.topK ?? SURVEY_TOP_K, queryType: "search", mentions: [doc.name] });
      o.into.push(...(await fanOut(session, doc.nodes.map((node) => [node, request] as const), signal)));
    }
  };
  await Promise.all(Array.from({ length: Math.min(o.concurrency ?? SURVEY_CONCURRENCY, docs.length) }, worker));
}

/** A file name short enough for a thinking step: its last path part, cut. */
export function shortName(name: string): string {
  const base = name.split(/[\\/]/).filter(Boolean).at(-1) ?? name;
  return length(base) > 40 ? `${cut(base, 37)}...` : base;
}
